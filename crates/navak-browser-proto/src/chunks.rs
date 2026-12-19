//! Ordered, bounded fragmentation of one oversized command at a time.
//! A transfer number is unique within a native port, independently of command identifiers.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::{
    Command, Id, Message,
    frame::{self, FrameError, MAX_TO_BROWSER},
};

/// Capability that permits a host to send command fragments.
pub const CAPABILITY: &str = "cmd_parts_v1";
/// Capability for an unchanged command body and a separate delivery ID.
pub const DELIVERY_CAPABILITY: &str = "cmd_delivery_v1";
/// Raw bytes per part. The Base64 representation and header fit in one native frame.
pub const PART_BYTES: usize = 512 * 1024;
/// Maximum reassembled JSON body.
pub const MAX_COMMAND: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
enum PartTag {
    #[serde(rename = "cmd_part")]
    Command,
}

/// One frame in an ordered command transfer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    #[serde(rename = "type")]
    kind: PartTag,
    /// Port-local strictly increasing transfer number (starting at one).
    pub transfer: u32,
    /// Echoed command ID for legacy fragments, or the ID in negotiated delivery metadata.
    pub id: Id,
    /// Zero-based position.
    pub index: usize,
    /// Byte length of the entire serialized command.
    pub total: usize,
    /// Base64 of one piece of that UTF-8 byte stream.
    pub data: String,
}

/// A refusal before dispatching any command.
#[derive(Debug, Error)]
pub enum ChunkError {
    /// Serialization exceeded the logical-message bound.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// Transfer is malformed, interleaved, replayed or out of order.
    #[error("invalid command fragment")]
    Invalid,
    /// A stream ended while a command was incomplete.
    #[error("incomplete command transfer")]
    Incomplete,
}

/// The sender keeps one serialized command and encodes parts on demand.
pub fn split_command(
    message: &Value,
    transfer: u32,
) -> Result<impl Iterator<Item = Part> + use<>, ChunkError> {
    if transfer == 0 {
        return Err(ChunkError::Invalid);
    }
    let id = fragment_id(message)?;
    let bytes = frame::encode_body(message, MAX_COMMAND)?;
    if bytes.len() <= MAX_TO_BROWSER {
        return Err(ChunkError::Invalid);
    }
    Ok(parts(bytes, transfer, id))
}

/// Prepare the original JSON body, including its original ID, for a negotiated delivery.
/// The metadata and every part use the host's delivery ID. Even a small body has a
/// transfer number, so a late body cannot be attached to the next command.
pub fn split_delivery(
    message: &Value,
    transfer: u32,
    delivery: &str,
) -> Result<(usize, impl Iterator<Item = Part> + use<>), ChunkError> {
    if transfer == 0
        || message["type"] != "cmd"
        || delivery.len() != 22
        || !delivery
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || !(message["id"].is_string() || message["id"].as_u64().is_some())
    {
        return Err(ChunkError::Invalid);
    }
    let bytes = frame::encode_body(message, MAX_COMMAND)?;
    let total = bytes.len();
    if total > MAX_TO_BROWSER {
        fragment_id(message)?;
    }
    Ok((total, parts(bytes, transfer, Id::Text(delivery.to_owned()))))
}

fn fragment_id(message: &Value) -> Result<Id, ChunkError> {
    if message["type"] != "cmd"
        || message["session"].as_str().is_none_or(str::is_empty)
        || message["method"].as_str().is_none_or(str::is_empty)
    {
        return Err(ChunkError::Invalid);
    }
    let id = match &message["id"] {
        Value::String(s) if s.len() <= 128 => Id::Text(s.clone()),
        value => Id::Number(value.as_u64().ok_or(ChunkError::Invalid)?),
    };
    id.fits_header().then_some(id).ok_or(ChunkError::Invalid)
}

fn parts(bytes: Vec<u8>, transfer: u32, id: Id) -> impl Iterator<Item = Part> {
    let total = bytes.len();
    (0..total.div_ceil(PART_BYTES)).map(move |index| {
        let start = index * PART_BYTES;
        Part {
            kind: PartTag::Command,
            transfer,
            id: id.clone(),
            index,
            total,
            data: STANDARD.encode(&bytes[start..(start + PART_BYTES).min(total)]),
        }
    })
}

struct Assembly {
    transfer: u32,
    id: Id,
    total: usize,
    next: usize,
    bytes: Vec<u8>,
}

/// Reference receiver for the original `cmd_parts_v1` format on one native port.
#[derive(Default)]
pub struct Assembler {
    highest: u32,
    pending: Option<Assembly>,
}

impl Assembler {
    /// Discard pending data on stop or engine reconnect. A used transfer cannot be restarted.
    pub fn discard(&mut self) {
        self.pending = None;
    }

    /// Signal an incomplete command when a stream ends.
    pub fn finish(&mut self) -> Result<(), ChunkError> {
        if self.pending.take().is_some() {
            Err(ChunkError::Incomplete)
        } else {
            Ok(())
        }
    }

    /// Accept one part, invalidating any partial transfer on a bad part.
    pub fn push(&mut self, part: Part) -> Result<Option<Command>, ChunkError> {
        let first = part.transfer > self.highest;
        self.highest = self.highest.max(part.transfer);
        let mut state = match (first, self.pending.take()) {
            (true, None) if part.index == 0 => Assembly {
                transfer: part.transfer,
                id: part.id.clone(),
                total: part.total,
                next: 0,
                bytes: Vec::new(),
            },
            (false, Some(state)) => state,
            _ => return Err(ChunkError::Invalid),
        };
        if !part.id.fits_header()
            || state.id != part.id
            || part.transfer != state.transfer
            || !(MAX_TO_BROWSER + 1..=MAX_COMMAND).contains(&part.total)
            || part.total != state.total
            || state.next != part.index
        {
            return Err(ChunkError::Invalid);
        }
        let take = (part.total - state.bytes.len()).min(PART_BYTES);
        if part.data.len() != take.div_ceil(3) * 4 {
            return Err(ChunkError::Invalid);
        }
        let data = STANDARD
            .decode(&part.data)
            .map_err(|_| ChunkError::Invalid)?;
        if data.len() != take {
            return Err(ChunkError::Invalid);
        }
        state.bytes.extend_from_slice(&data);
        if state.bytes.len() == part.total {
            let message = serde_json::from_slice(&state.bytes).map_err(|_| ChunkError::Invalid)?;
            return match message {
                Message::Cmd(cmd)
                    if cmd.id == part.id && !cmd.session.is_empty() && !cmd.method.is_empty() =>
                {
                    Ok(Some(cmd))
                }
                _ => Err(ChunkError::Invalid),
            };
        }
        state.next += 1;
        self.pending = Some(state);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn large() -> Value {
        json!({"type":"cmd","id":"q7","session":"owner","method":"example","params":{"text":"界🪁".repeat(5*1024*1024/7 + 1)}})
    }

    #[test]
    fn five_mebibytes_round_trip_in_bounded_native_frames_even_across_utf8_boundaries() {
        let source = large();
        let mut receiver = Assembler::default();
        let mut result = None;
        for part in split_command(&source, 1).unwrap() {
            let wire = serde_json::to_value(part).unwrap();
            assert_eq!(wire["type"], "cmd_part");
            let frame = frame::encode_frame(&wire, MAX_TO_BROWSER).unwrap();
            let msg = frame::read_frame(&mut frame.as_slice(), MAX_TO_BROWSER)
                .unwrap()
                .unwrap();
            result = receiver.push(serde_json::from_value(msg).unwrap()).unwrap();
        }
        assert_eq!(
            serde_json::to_value(Message::Cmd(result.unwrap())).unwrap(),
            source
        );
        assert!(receiver.finish().is_ok());
    }

    #[test]
    fn a_repeated_or_missing_part_invalidates_the_entire_transfer() {
        let parts: Vec<_> = split_command(&large(), 9).unwrap().collect();
        let mut receiver = Assembler::default();
        assert!(receiver.push(parts[0].clone()).unwrap().is_none());
        assert!(receiver.push(parts[0].clone()).is_err());
        assert!(receiver.push(parts[1].clone()).is_err());
        let mut receiver = Assembler::default();
        receiver.push(parts[0].clone()).unwrap();
        assert!(receiver.push(parts[2].clone()).is_err());
        let mut receiver = Assembler::default();
        receiver.push(parts[0].clone()).unwrap();
        assert!(receiver.finish().is_err());
        assert!(receiver.push(parts[0].clone()).is_err());
    }

    #[test]
    fn bounded_length_and_discard_prevent_partial_execution() {
        let mut input = large();
        input["params"] = Value::String("x".repeat(MAX_COMMAND));
        assert!(matches!(
            split_command(&input, 1),
            Err(ChunkError::Frame(FrameError::TooLarge { .. }))
        ));
        let mut parts = split_command(&large(), 1).unwrap();
        let first = parts.next().unwrap();
        let mut receiver = Assembler::default();
        receiver.push(first.clone()).unwrap();
        receiver.discard();
        assert!(receiver.push(parts.next().unwrap()).is_err());
        let mut invalid = first.clone();
        invalid.total = MAX_COMMAND + 1;
        assert!(Assembler::default().push(invalid).is_err());
        let mut invalid = first;
        invalid.data = "=".repeat(4);
        assert!(Assembler::default().push(invalid).is_err());
    }
}
