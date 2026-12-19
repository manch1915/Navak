//! The drafts of every session in one file of the window's data folder, so
//! a draft outlives a restart. Plain JSON: `{"version":1,"drafts":{"<session
//! id>": <draft>}}`. A write ([`SaveJob`]) reads the file, puts in only the
//! drafts this window changed and keeps the rest as they are, so two
//! windows never wipe each other's drafts; it holds a lock file for the
//! read and the write, and replaces the file whole through a temporary one
//! of its own, so a crash never leaves half a file. A file that cannot be
//! read is ignored (the drafts start empty), never fatal.
//!
//! Bounded: a draft longer than [`MAX_DRAFT_TEXT`] is not written, and the
//! file stops growing at [`MAX_FILE_BYTES`] (the most recently used drafts
//! first); the drafts left out are named ([`Saved`]) so their sessions say
//! so. An upload that was under way is put back as interrupted: its bytes
//! did not survive.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use navak_core::model::SessionId;
use serde_json::{Map, Value, json};

use super::attach::{AttachmentStatus, Refusal};
use super::draft::Draft;
use super::upload::read_limited;

/// The longest draft text that is written.
pub const MAX_DRAFT_TEXT: usize = 1024 * 1024;
/// The largest the file gets.
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// The format of the file.
const VERSION: u64 = 1;

/// Where the drafts live under the data folder.
pub fn path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("window").join("drafts.json")
}

/// The file's bytes for `drafts`, within [`MAX_FILE_BYTES`].
pub fn encode(drafts: &[(SessionId, Draft)]) -> Vec<u8> {
    encode_reporting(drafts).0
}

/// [`encode`], with the sessions whose drafts did not fit: earlier drafts
/// go first.
pub fn encode_reporting(drafts: &[(SessionId, Draft)]) -> (Vec<u8>, Vec<SessionId>) {
    let mut map = Map::new();
    let mut left_out = Vec::new();
    let mut total = 64;
    for (id, draft) in drafts {
        if draft.text.len() > MAX_DRAFT_TEXT {
            left_out.push(id.clone());
            continue;
        }
        let value = draft.to_json();
        let size = value.to_string().len() + id.0.len() + 8;
        if total + size > MAX_FILE_BYTES {
            left_out.push(id.clone());
            continue;
        }
        total += size;
        map.insert(id.0.clone(), value);
    }
    let file = json!({ "version": VERSION, "drafts": Value::Object(map) });
    (serde_json::to_vec(&file).unwrap_or_default(), left_out)
}

/// The drafts of a file's bytes; nothing when they are not a draft file.
/// An upload under way comes back interrupted.
pub fn decode(bytes: &[u8]) -> Vec<(SessionId, Draft)> {
    let Ok(file) = serde_json::from_slice::<Value>(bytes) else {
        return Vec::new();
    };
    if file.get("version").and_then(Value::as_u64) != Some(VERSION) {
        return Vec::new();
    }
    let Some(drafts) = file.get("drafts").and_then(Value::as_object) else {
        return Vec::new();
    };
    drafts
        .iter()
        .filter_map(|(id, value)| {
            let mut draft = Draft::from_json(value).ok()?;
            for item in &mut draft.attachments {
                if matches!(
                    item.status,
                    AttachmentStatus::Waiting | AttachmentStatus::Uploading { .. }
                ) {
                    item.status = AttachmentStatus::Refused(Refusal::Interrupted);
                }
            }
            Some((SessionId(id.clone()), draft))
        })
        .collect()
}

/// Reads the file at `path`; nothing when it is missing, too large or not
/// a draft file. Blocks.
pub fn read(path: &Path) -> Vec<(SessionId, Draft)> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return Vec::new();
    }
    // The size is checked on the bytes read: the file may grow meanwhile.
    read_limited(file, MAX_FILE_BYTES as u64 * 2).map_or_else(Vec::new, |bytes| decode(&bytes))
}

/// Writes `bytes` to `path` through a temporary file beside it. Blocks.
///
/// # Errors
/// When the folder cannot be made or the file cannot be written.
pub fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    // A name of its own: another window writing at the same moment must
    // not write into the same temporary file.
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_extension(format!("json.{}.{n}.tmp", std::process::id()));
    let written =
        std::fs::write(&temporary, bytes).and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Holds the drafts file for one read and write, against this window's
/// other writes and other windows'. A lock that cannot be taken is no
/// reason not to write.
fn hold(path: &Path) -> (MutexGuard<'static, ()>, Option<std::fs::File>) {
    static WINDOW: Mutex<()> = Mutex::new(());
    let guard = WINDOW.lock().unwrap_or_else(PoisonError::into_inner);
    let lock = path.parent().and_then(|folder| {
        std::fs::create_dir_all(folder).ok()?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(folder.join("drafts.lock"))
            .ok()?;
        file.lock().ok()?;
        Some(file)
    });
    (guard, lock)
}

/// What one write of the drafts file brings: for each session this window
/// changed since its last write, its draft now (`None`: no draft any more,
/// it was sent or emptied).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SaveJob {
    /// The sessions and their drafts, the most recently used first.
    pub changes: Vec<(SessionId, Option<Draft>)>,
}

/// How a write of the drafts file went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// Sessions whose drafts the file could not take.
    pub left_out: Vec<SessionId>,
}

impl SaveJob {
    /// Writes the changes into the file at `path`: the drafts of sessions
    /// this window did not change stay as the file has them, so another
    /// window's drafts survive. Blocks.
    ///
    /// # Errors
    /// When the file cannot be written.
    pub fn run(&self, path: &Path) -> std::io::Result<Saved> {
        let held = hold(path);
        let changed: HashSet<&SessionId> = self.changes.iter().map(|(id, _)| id).collect();
        let mut drafts: Vec<(SessionId, Draft)> = self
            .changes
            .iter()
            .filter_map(|(id, draft)| Some((id.clone(), draft.clone()?)))
            .collect();
        drafts.extend(
            read(path)
                .into_iter()
                .filter(|(id, _)| !changed.contains(id)),
        );
        let (bytes, left_out) = encode_reporting(&drafts);
        write(path, &bytes)?;
        drop(held);
        Ok(Saved {
            left_out: left_out
                .into_iter()
                .filter(|id| changed.contains(id))
                .collect(),
        })
    }
}

/// Whether a change of a draft still waits for its write.
#[derive(Clone, Copy, Debug, Default)]
pub struct SaveDue {
    due: bool,
}

impl SaveDue {
    /// A draft changed.
    pub fn changed(&mut self) {
        self.due = true;
    }

    /// The pause after the last change is over: whether to write now.
    pub fn fire(&mut self) -> bool {
        std::mem::take(&mut self.due)
    }

    /// The window is going: whether a change still waits to be written.
    pub fn closing(&mut self) -> bool {
        std::mem::take(&mut self.due)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::attach::{Attachment, AttachmentId, AttachmentKind};
    use crate::composer::buffer::{Chip, ChipKind};

    fn draft(text: &str) -> Draft {
        Draft {
            text: text.to_owned(),
            anchor: 0,
            head: text.len(),
            chips: Vec::new(),
            attachments: Vec::new(),
            sent: None,
        }
    }

    #[test]
    fn drafts_with_chips_and_attachments_survive_the_file() {
        let wire = "@src/main.rs";
        let mut with_chip = draft(&format!("{wire} глянь"));
        with_chip.chips.push(Chip {
            range: 0..wire.len(),
            kind: ChipKind::Path("src/main.rs".to_owned()),
        });
        with_chip.attachments = vec![
            Attachment {
                id: AttachmentId(1),
                name: "a.png".to_owned(),
                bytes: 10,
                kind: AttachmentKind::Image,
                status: AttachmentStatus::Ready {
                    engine_id: "e1".to_owned(),
                },
            },
            Attachment {
                id: AttachmentId(2),
                name: "b.txt".to_owned(),
                bytes: 10,
                kind: AttachmentKind::File,
                status: AttachmentStatus::Uploading { sent: 3 },
            },
        ];
        let drafts = vec![(SessionId("s1".to_owned()), with_chip.clone())];
        let dir = tempfile::tempdir().expect("temp");
        let path = path_in(dir.path());
        write(&path, &encode(&drafts)).expect("written");
        let back = read(&path);
        assert_eq!(back.len(), 1);
        let (id, restored) = &back[0];
        assert_eq!(id.0, "s1");
        assert_eq!(restored.text, with_chip.text);
        assert_eq!(restored.chips, with_chip.chips);
        assert_eq!(
            restored.attachments[0].status,
            with_chip.attachments[0].status
        );
        assert_eq!(
            restored.attachments[1].status,
            AttachmentStatus::Refused(Refusal::Interrupted),
            "an upload does not survive a restart"
        );
    }

    #[test]
    fn a_broken_file_gives_no_drafts_and_large_drafts_are_left_out() {
        assert!(decode(b"{not json").is_empty());
        assert!(decode(br#"{"version":9,"drafts":{}}"#).is_empty());
        let huge = draft(&"x".repeat(MAX_DRAFT_TEXT + 1));
        let small = draft("коротко");
        let bytes = encode(&[
            (SessionId("big".to_owned()), huge),
            (SessionId("small".to_owned()), small),
        ]);
        let back = decode(&bytes);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].0.0, "small");
    }

    #[test]
    fn the_file_stays_within_its_bound() {
        let text = "y".repeat(MAX_DRAFT_TEXT);
        let drafts: Vec<_> = (0..20)
            .map(|n| (SessionId(format!("s{n}")), draft(&text)))
            .collect();
        assert!(encode(&drafts).len() <= MAX_FILE_BYTES);
    }
}
