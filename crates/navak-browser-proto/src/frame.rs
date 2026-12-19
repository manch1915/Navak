//! Native messaging frames: a 32-bit length in little-endian order, then UTF-8 JSON.
//!
//! Rust's stdin and stdout on Windows are raw handles without the C runtime's text mode,
//! so no `\n` to `\r\n` translation happens and nothing has to switch them to binary.

use std::io::{self, Read, Write};

use serde_json::Value;
use thiserror::Error;

/// Largest frame Chrome accepts from a host (1 MiB); larger ones break the port.
pub const MAX_TO_BROWSER: usize = 1024 * 1024;

/// Largest frame the host accepts from the browser.
///
/// Chrome allows 64 MiB, but no message of ours comes near 8 MiB; refusing early keeps a
/// broken or hostile sender from making the host allocate tens of megabytes.
pub const MAX_FROM_BROWSER: usize = 8 * 1024 * 1024;

/// What went wrong with one frame.
#[derive(Debug, Error)]
pub enum FrameError {
    /// The stream ended inside a length prefix or a body.
    #[error("frame cut short: expected {expected} bytes, got {got}")]
    Truncated {
        /// Bytes the frame needed.
        expected: usize,
        /// Bytes that arrived before the end of the stream.
        got: usize,
    },
    /// The length prefix (or the encoded message) exceeds the limit for that direction.
    #[error("frame of {len} bytes exceeds the {limit} byte limit")]
    TooLarge {
        /// Length of the frame.
        len: usize,
        /// Limit for this direction.
        limit: usize,
    },
    /// The body is not valid UTF-8 JSON.
    #[error("frame body is not valid JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    /// Reading or writing the stream failed.
    #[error("frame i/o failed: {0}")]
    Io(#[from] io::Error),
}

/// Reads one frame of at most `limit` bytes.
///
/// Returns `Ok(None)` when the stream ends cleanly between frames, which is how the
/// browser tells the host to exit.
pub fn read_frame<R: Read>(reader: &mut R, limit: usize) -> Result<Option<Value>, FrameError> {
    let mut header = [0u8; 4];
    let got = read_full(reader, &mut header)?;
    if got == 0 {
        return Ok(None);
    }
    if got < header.len() {
        return Err(FrameError::Truncated {
            expected: header.len(),
            got,
        });
    }
    let len = u32::from_le_bytes(header) as usize;
    if len > limit {
        return Err(FrameError::TooLarge { len, limit });
    }
    let mut body = vec![0u8; len];
    let got = read_full(reader, &mut body)?;
    if got < len {
        return Err(FrameError::Truncated { expected: len, got });
    }
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Encodes `message` as one frame of at most `limit` body bytes.
pub fn encode_frame(message: &Value, limit: usize) -> Result<Vec<u8>, FrameError> {
    let body = encode_body(message, limit)?;
    let len = u32::try_from(body.len()).map_err(|_| FrameError::TooLarge {
        len: body.len(),
        limit,
    })?;
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Counts the encoded length while retaining at most `limit` body bytes.
pub(crate) fn encode_body(message: &Value, limit: usize) -> Result<Vec<u8>, FrameError> {
    struct Bounded {
        bytes: Vec<u8>,
        len: usize,
        limit: usize,
    }
    impl Write for Bounded {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.len = self.len.saturating_add(buf.len());
            if self.len <= self.limit {
                self.bytes.extend_from_slice(buf);
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Bounded {
        bytes: Vec::new(),
        len: 0,
        limit,
    };
    serde_json::to_writer(&mut sink, message)?;
    if sink.len > limit {
        return Err(FrameError::TooLarge {
            len: sink.len,
            limit,
        });
    }
    Ok(sink.bytes)
}

/// Writes one frame to the browser and flushes, so the browser sees it at once.
pub fn write_frame<W: Write>(writer: &mut W, message: &Value) -> Result<(), FrameError> {
    let bytes = encode_frame(message, MAX_TO_BROWSER)?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

/// Fills `buf` unless the stream ends first; returns how many bytes arrived.
fn read_full<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    fn raw(len: u32, body: &[u8]) -> Vec<u8> {
        let mut v = len.to_le_bytes().to_vec();
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn round_trip_keeps_message_and_uses_byte_length() {
        let msg = json!({"type": "cmd", "id": 7, "text": "привет"});
        let bytes = encode_frame(&msg, MAX_TO_BROWSER).unwrap();
        let body_len = serde_json::to_vec(&msg).unwrap().len();
        assert_eq!(
            u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize,
            body_len
        );
        let mut cur = Cursor::new(bytes);
        assert_eq!(read_frame(&mut cur, MAX_FROM_BROWSER).unwrap(), Some(msg));
        assert_eq!(read_frame(&mut cur, MAX_FROM_BROWSER).unwrap(), None);
    }

    #[test]
    fn several_frames_in_one_stream() {
        let mut stream = Vec::new();
        for i in 0..3 {
            stream.extend(encode_frame(&json!({"n": i}), MAX_TO_BROWSER).unwrap());
        }
        let mut cur = Cursor::new(stream);
        for i in 0..3 {
            assert_eq!(read_frame(&mut cur, 1024).unwrap(), Some(json!({"n": i})));
        }
        assert!(read_frame(&mut cur, 1024).unwrap().is_none());
    }

    #[test]
    fn cut_header_is_truncated() {
        let mut cur = Cursor::new(vec![5u8, 0]);
        assert!(matches!(
            read_frame(&mut cur, 1024),
            Err(FrameError::Truncated {
                expected: 4,
                got: 2
            })
        ));
    }

    #[test]
    fn cut_body_is_truncated() {
        let mut cur = Cursor::new(raw(10, b"{\"a\":"));
        assert!(matches!(
            read_frame(&mut cur, 1024),
            Err(FrameError::Truncated {
                expected: 10,
                got: 5
            })
        ));
    }

    #[test]
    fn oversized_length_is_refused_before_reading_body() {
        // Only the prefix is present: the limit must trip before any allocation or read.
        let mut cur = Cursor::new(raw((MAX_FROM_BROWSER + 1) as u32, b""));
        assert!(matches!(
            read_frame(&mut cur, MAX_FROM_BROWSER),
            Err(FrameError::TooLarge { .. })
        ));
    }

    #[test]
    fn frame_exactly_at_limit_is_accepted_and_one_more_byte_is_not() {
        // A JSON string padded so the encoded body is exactly the limit.
        let limit = MAX_TO_BROWSER;
        let pad = "x".repeat(limit - 2);
        let at_limit = Value::String(pad.clone());
        assert_eq!(encode_frame(&at_limit, limit).unwrap().len(), 4 + limit);
        let over = Value::String(format!("{pad}x"));
        assert!(matches!(
            encode_frame(&over, limit),
            Err(FrameError::TooLarge { len, limit: MAX_TO_BROWSER }) if len == MAX_TO_BROWSER + 1
        ));
    }

    #[test]
    fn host_to_browser_limit_is_one_mebibyte() {
        let big = Value::String("y".repeat(MAX_TO_BROWSER));
        let mut sink = Vec::new();
        assert!(matches!(
            write_frame(&mut sink, &big),
            Err(FrameError::TooLarge { .. })
        ));
        assert!(sink.is_empty(), "nothing may reach the browser");
    }

    #[test]
    fn invalid_json_is_reported() {
        let mut cur = Cursor::new(raw(3, b"{x}"));
        assert!(matches!(
            read_frame(&mut cur, 1024),
            Err(FrameError::InvalidJson(_))
        ));
    }

    #[test]
    fn empty_body_is_invalid_json() {
        let mut cur = Cursor::new(raw(0, b""));
        assert!(matches!(
            read_frame(&mut cur, 1024),
            Err(FrameError::InvalidJson(_))
        ));
    }
}
