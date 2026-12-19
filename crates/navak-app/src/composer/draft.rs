//! A snapshot of the field that can be kept and put back: the text, the
//! caret and selection, the chips and the attachments. It is plain JSON, so
//! a later step can write it to the window's draft file; nothing here
//! touches the disk.
//!
//! An attachment that was on its way when the snapshot was taken comes
//! back waiting: an upload does not survive a restart, a ready one keeps
//! its engine id.

use std::ops::Range;

use navak_core::model::DeliveryMode;
use serde_json::{Value, json};

use super::attach::{Attachment, AttachmentId, AttachmentKind, AttachmentStatus, Refusal};
use super::buffer::{Chip, ChipKind};

/// The format of [`Draft::to_json`]; a draft of another version is not
/// read.
pub const DRAFT_VERSION: u64 = 1;

/// Bytes of text the input may read to place a restored draft's chips as
/// tokens. It checks each token's ends by reading the text from its start,
/// on the window's thread; chips past this stay plain text.
pub const TOKEN_SCAN_BYTES: usize = 2 * 1024 * 1024;

/// A snapshot of the field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    /// The text.
    pub text: String,
    /// Where the selection started.
    pub anchor: usize,
    /// The caret.
    pub head: usize,
    /// The chips.
    pub chips: Vec<Chip>,
    /// The attachments.
    pub attachments: Vec<Attachment>,
    /// The draft went as a message whose answer has not come: kept on disk
    /// so that after a restart it goes again under the same id.
    pub sent: Option<SentMark>,
}

/// A message on its way, as the drafts file keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentMark {
    /// The id it went under.
    pub client_id: String,
    /// How it was delivered.
    pub delivery: DeliveryMode,
    /// When its first attempt went, in seconds since 1970.
    pub at: u64,
}

/// Why a saved draft cannot be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DraftError {
    /// Another format version.
    #[error("draft version {0} is not {DRAFT_VERSION}")]
    Version(u64),
    /// A field is missing or of the wrong type.
    #[error("draft field `{0}` is missing or malformed")]
    Field(&'static str),
}

impl Draft {
    /// Whether keeping it is pointless: no text and no attachments.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.attachments.is_empty()
    }

    /// The chips the text input gets as tokens when the draft is put back,
    /// within [`TOKEN_SCAN_BYTES`] of the input's reading. Up to a full send's worth
    /// of native picks always stay tokens so editing a long draft preserves its attachments.
    pub fn token_chips(&self) -> Vec<&Chip> {
        let mut left = TOKEN_SCAN_BYTES;
        let mut extra_picks = navak_core::preview::MAX_PICKED_ELEMENTS;
        let mut chips = Vec::new();
        for chip in &self.chips {
            if self.text.get(chip.range.clone()).is_none() {
                continue;
            }
            // The input reads the text up to each end of the token.
            let cost = chip.range.start + chip.range.end;
            if cost <= left {
                left -= cost;
            } else if matches!(chip.kind, ChipKind::PageElement(_)) && extra_picks > 0 {
                extra_picks -= 1;
            } else {
                continue;
            }
            chips.push(chip);
        }
        chips
    }

    /// The draft as JSON.
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "version": DRAFT_VERSION,
            "text": self.text,
            "anchor": self.anchor,
            "head": self.head,
            "chips": self.chips.iter().filter_map(legacy_chip_json).collect::<Vec<_>>(),
            "attachments": self.attachments.iter().map(attachment_json).collect::<Vec<_>>(),
        });
        // v1 readers reject unknown entries in "chips". They ignore this optional field
        // and still show the complete element reference in the ordinary draft text.
        let elements: Vec<_> = self
            .chips
            .iter()
            .filter_map(|chip| {
                let ChipKind::PageElement(element) = &chip.kind else {
                    return None;
                };
                Some(json!({"start": chip.range.start, "end": chip.range.end, "element": element}))
            })
            .collect();
        if !elements.is_empty() {
            value["page_elements"] = Value::Array(elements);
        }
        if let (Some(mark), Some(map)) = (&self.sent, value.as_object_mut()) {
            let delivery = match mark.delivery {
                DeliveryMode::AfterTurn => "after_turn",
                DeliveryMode::Steer => "steer",
            };
            map.insert(
                "sent".to_owned(),
                json!({ "client_id": mark.client_id, "delivery": delivery, "at": mark.at }),
            );
        }
        value
    }

    /// A draft from [`Self::to_json`]. Positions and chips that do not fit
    /// the text are put right when the draft is restored, not here.
    pub fn from_json(value: &Value) -> Result<Self, DraftError> {
        let version = value
            .get("version")
            .and_then(Value::as_u64)
            .ok_or(DraftError::Field("version"))?;
        if version != DRAFT_VERSION {
            return Err(DraftError::Version(version));
        }
        let text = string(value, "text")?;
        let anchor = number(value, "anchor")?;
        let head = number(value, "head")?;
        let mut chips: Vec<Chip> = array(value, "chips")?
            .iter()
            .map(chip_from)
            .collect::<Result<_, _>>()?;
        if let Some(elements) = value.get("page_elements").and_then(Value::as_array) {
            // Ignore damaged optional metadata; the text and legacy chips still belong
            // to the draft. A different selector at the same offsets stays plain text.
            chips.extend(elements.iter().filter_map(|item| {
                let range = number(item, "start").ok()?..number(item, "end").ok()?;
                let covered = text.get(range.clone())?;
                let element = serde_json::from_value(item.get("element")?.clone()).ok()?;
                let kind = ChipKind::PageElement(element);
                (covered == kind.wire()).then_some(Chip { range, kind })
            }));
            chips.sort_by_key(|chip| chip.range.start);
        }
        let attachments = array(value, "attachments")?
            .iter()
            .map(attachment_from)
            .collect::<Result<_, _>>()?;
        // A mark that cannot be read is no reason to lose the draft.
        let sent = value.get("sent").and_then(|mark| {
            Some(SentMark {
                client_id: mark.get("client_id")?.as_str()?.to_owned(),
                delivery: match mark.get("delivery")?.as_str()? {
                    "steer" => DeliveryMode::Steer,
                    _ => DeliveryMode::AfterTurn,
                },
                at: mark.get("at")?.as_u64()?,
            })
        });
        Ok(Self {
            text,
            anchor,
            head,
            chips,
            attachments,
            sent,
        })
    }
}

fn string(value: &Value, key: &'static str) -> Result<String, DraftError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(DraftError::Field(key))
}

fn number(value: &Value, key: &'static str) -> Result<usize, DraftError> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(DraftError::Field(key))
}

fn array<'v>(value: &'v Value, key: &'static str) -> Result<&'v Vec<Value>, DraftError> {
    value
        .get(key)
        .and_then(Value::as_array)
        .ok_or(DraftError::Field(key))
}

fn legacy_chip_json(chip: &Chip) -> Option<Value> {
    let (kind, value) = match &chip.kind {
        ChipKind::Path(path) => ("path", path),
        ChipKind::Command(name) => ("command", name),
        ChipKind::PageElement(_) => return None,
    };
    Some(json!({ "start": chip.range.start, "end": chip.range.end, "kind": kind, "value": value }))
}

fn chip_from(value: &Value) -> Result<Chip, DraftError> {
    let range: Range<usize> = number(value, "start")?..number(value, "end")?;
    let text = string(value, "value")?;
    let kind = match value.get("kind").and_then(Value::as_str) {
        Some("path") => ChipKind::Path(text),
        Some("command") => ChipKind::Command(text),
        _ => return Err(DraftError::Field("kind")),
    };
    Ok(Chip { range, kind })
}

fn attachment_json(item: &Attachment) -> Value {
    let kind = match item.kind {
        AttachmentKind::Image => "image",
        AttachmentKind::File => "file",
    };
    let (status, detail) = match &item.status {
        AttachmentStatus::Waiting | AttachmentStatus::Uploading { .. } => ("waiting", None),
        AttachmentStatus::Ready { engine_id } => ("ready", Some(engine_id.clone())),
        AttachmentStatus::Refused(why) => ("refused", Some(refusal_name(*why).to_owned())),
    };
    json!({
        "id": item.id.0,
        "name": item.name,
        "bytes": item.bytes,
        "kind": kind,
        "status": status,
        "detail": detail,
    })
}

fn attachment_from(value: &Value) -> Result<Attachment, DraftError> {
    let kind = match value.get("kind").and_then(Value::as_str) {
        Some("image") => AttachmentKind::Image,
        Some("file") => AttachmentKind::File,
        _ => return Err(DraftError::Field("kind")),
    };
    let detail = value.get("detail").and_then(Value::as_str);
    let status = match (value.get("status").and_then(Value::as_str), detail) {
        (Some("waiting"), _) => AttachmentStatus::Waiting,
        (Some("ready"), Some(id)) => AttachmentStatus::Ready {
            engine_id: id.to_owned(),
        },
        (Some("refused"), Some(why)) => {
            AttachmentStatus::Refused(refusal_from(why).ok_or(DraftError::Field("detail"))?)
        }
        _ => return Err(DraftError::Field("status")),
    };
    Ok(Attachment {
        id: AttachmentId(
            value
                .get("id")
                .and_then(Value::as_u64)
                .ok_or(DraftError::Field("id"))?,
        ),
        name: string(value, "name")?,
        bytes: value
            .get("bytes")
            .and_then(Value::as_u64)
            .ok_or(DraftError::Field("bytes"))?,
        kind,
        status,
    })
}

fn refusal_name(why: Refusal) -> &'static str {
    match why {
        Refusal::TooLarge => "too_large",
        Refusal::Unsupported => "unsupported",
        Refusal::NotFound => "not_found",
        Refusal::EngineTooOld => "engine_too_old",
        Refusal::Failed => "failed",
        Refusal::Interrupted => "interrupted",
        Refusal::Busy => "busy",
    }
}

fn refusal_from(name: &str) -> Option<Refusal> {
    Some(match name {
        "too_large" => Refusal::TooLarge,
        "unsupported" => Refusal::Unsupported,
        "not_found" => Refusal::NotFound,
        "engine_too_old" => Refusal::EngineTooOld,
        "failed" => Refusal::Failed,
        "interrupted" => Refusal::Interrupted,
        "busy" => Refusal::Busy,
        _ => return None,
    })
}
