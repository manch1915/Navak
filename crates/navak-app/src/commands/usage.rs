//! How often and how lately each palette entry was chosen, in a file of
//! the window's data folder (`window/palette.json`), so frequent and recent
//! commands and sessions come first after a restart.
//!
//! Plain JSON: `{"version":1,"used":{"<key>":[<count>,<last ms>]}}`, keys
//! `cmd:<action name>` and `session:<id>`. Bounded to [`MAX_ENTRIES`] (the
//! least recently used go first). Read and written off the interface
//! thread; a file that cannot be read is ignored, never fatal. Each write
//! merges with the file, so a save that lands late keeps later choices; two
//! windows writing at the very same moment can still lose one, a ranking
//! hint.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value, json};

/// The most entries kept.
pub const MAX_ENTRIES: usize = 500;
/// The largest file read.
const MAX_FILE_BYTES: u64 = 256 * 1024;
const VERSION: u64 = 1;

/// Where the file lives under the data folder.
pub fn path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("window").join("palette.json")
}

/// One entry's use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Use {
    /// How many times it was chosen.
    pub count: u32,
    /// When last, in milliseconds since the Unix epoch.
    pub last_ms: i64,
}

/// Uses by key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    used: HashMap<String, Use>,
}

/// The key of a command.
pub fn command_key(id: &str) -> String {
    format!("cmd:{id}")
}

/// The key of a session.
pub fn session_key(id: &str) -> String {
    format!("session:{id}")
}

impl Usage {
    /// The use of `key`, if any.
    pub fn get(&self, key: &str) -> Option<Use> {
        self.used.get(key).copied()
    }

    /// How many keys are known.
    pub fn len(&self) -> usize {
        self.used.len()
    }

    /// Whether nothing was used yet.
    pub fn is_empty(&self) -> bool {
        self.used.is_empty()
    }

    /// Counts a choice of `key` at `now_ms`, keeping at most
    /// [`MAX_ENTRIES`].
    pub fn record(&mut self, key: String, now_ms: i64) {
        let entry = self.used.entry(key).or_default();
        entry.count = entry.count.saturating_add(1);
        entry.last_ms = now_ms;
        self.trim();
    }

    /// Takes in uses read from the file, keeping the larger count and the
    /// later time of each key: choices made before the file was read stay.
    pub fn merge(&mut self, other: Usage) {
        for (key, theirs) in other.used {
            let ours = self.used.entry(key).or_default();
            ours.count = ours.count.max(theirs.count);
            ours.last_ms = ours.last_ms.max(theirs.last_ms);
        }
        self.trim();
    }

    fn trim(&mut self) {
        if self.used.len() <= MAX_ENTRIES {
            return;
        }
        let mut by_age: Vec<(String, i64)> = self
            .used
            .iter()
            .map(|(key, used)| (key.clone(), used.last_ms))
            .collect();
        by_age.sort_by_key(|(_, last)| *last);
        let extra = self.used.len() - MAX_ENTRIES;
        for (key, _) in by_age.into_iter().take(extra) {
            self.used.remove(&key);
        }
    }

    /// Keys by last use, newest first.
    pub fn recent(&self) -> Vec<(&str, Use)> {
        let mut all: Vec<(&str, Use)> = self
            .used
            .iter()
            .map(|(key, used)| (key.as_str(), *used))
            .collect();
        all.sort_by(|a, b| b.1.last_ms.cmp(&a.1.last_ms).then(a.0.cmp(b.0)));
        all
    }

    /// The file's bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut map = Map::new();
        for (key, used) in &self.used {
            map.insert(key.clone(), json!([used.count, used.last_ms]));
        }
        serde_json::to_vec(&json!({ "version": VERSION, "used": Value::Object(map) }))
            .unwrap_or_default()
    }

    /// Uses from a file's bytes; empty when they are not this file.
    pub fn decode(bytes: &[u8]) -> Self {
        let Ok(file) = serde_json::from_slice::<Value>(bytes) else {
            return Self::default();
        };
        if file.get("version").and_then(Value::as_u64) != Some(VERSION) {
            return Self::default();
        }
        let Some(used) = file.get("used").and_then(Value::as_object) else {
            return Self::default();
        };
        let mut usage = Self::default();
        for (key, value) in used {
            let pair = value.as_array();
            let count = pair
                .and_then(|pair| pair.first())
                .and_then(Value::as_u64)
                .and_then(|count| u32::try_from(count).ok());
            let last = pair.and_then(|pair| pair.get(1)).and_then(Value::as_i64);
            if let (Some(count), Some(last_ms)) = (count, last) {
                usage.used.insert(key.clone(), Use { count, last_ms });
            }
        }
        usage.trim();
        usage
    }

    /// Reads the file at `path`; empty when missing or too large. Blocks.
    pub fn read(path: &Path) -> Self {
        use std::io::Read as _;
        let Ok(file) = std::fs::File::open(path) else {
            return Self::default();
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_FILE_BYTES
        {
            return Self::default();
        }
        Self::decode(&bytes)
    }

    /// Writes the file at `path` whole, through a temporary file, merged
    /// with what the file holds. Blocks.
    ///
    /// Saves run detached and can finish out of order: merging (the larger
    /// count, the later time) means an older snapshot that lands last cannot
    /// take a later choice away. Saves of this process take turns, so none
    /// reads the file while another replaces it.
    ///
    /// # Errors
    /// When the folder cannot be made or the file cannot be written.
    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        static WRITING: Mutex<()> = Mutex::new(());
        let _turn = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut merged = Self::read(path);
        merged.merge(self.clone());
        crate::composer::store::write(path, &merged.encode())
    }
}

/// A rank bonus for `used` at `now_ms`: more uses and more recent ones
/// weigh more, capped so a frequent command never beats a much better
/// textual match.
pub fn bonus(used: Option<Use>, now_ms: i64) -> u32 {
    const HOUR: i64 = 3_600_000;
    let Some(used) = used else {
        return 0;
    };
    let age = now_ms.saturating_sub(used.last_ms);
    let recency = match age {
        a if a < HOUR => 4,
        a if a < 24 * HOUR => 3,
        a if a < 7 * 24 * HOUR => 2,
        _ => 1,
    };
    (used.count.min(10) * recency).min(30) * 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_round_trips_and_garbage_reads_as_empty() {
        let mut usage = Usage::default();
        usage.record(command_key("sidebar::TogglePin"), 10);
        usage.record(command_key("sidebar::TogglePin"), 20);
        usage.record(session_key("s1"), 15);
        let back = Usage::decode(&usage.encode());
        assert_eq!(back, usage);
        assert_eq!(
            back.get("cmd:sidebar::TogglePin"),
            Some(Use {
                count: 2,
                last_ms: 20
            })
        );
        assert!(Usage::decode(b"not json").is_empty());
        assert!(Usage::decode(br#"{"version":9,"used":{}}"#).is_empty());
        assert!(Usage::decode(br#"{"version":1,"used":{"k":["x",1]}}"#).is_empty());
    }

    #[test]
    fn the_oldest_entries_go_beyond_the_bound() {
        let mut usage = Usage::default();
        for n in 0..(MAX_ENTRIES as i64 + 20) {
            usage.record(format!("cmd:{n}"), n);
        }
        assert_eq!(usage.len(), MAX_ENTRIES);
        assert!(usage.get("cmd:0").is_none());
        assert!(usage.get(&format!("cmd:{}", MAX_ENTRIES + 19)).is_some());
        assert_eq!(usage.recent()[0].0, format!("cmd:{}", MAX_ENTRIES + 19));
    }

    #[test]
    fn a_merge_keeps_choices_made_before_the_file_was_read() {
        let mut ours = Usage::default();
        ours.record("cmd:a".to_owned(), 100);
        let mut file = Usage::default();
        file.record("cmd:a".to_owned(), 50);
        file.record("cmd:a".to_owned(), 60);
        file.record("cmd:b".to_owned(), 70);
        ours.merge(file);
        assert_eq!(
            ours.get("cmd:a"),
            Some(Use {
                count: 2,
                last_ms: 100
            })
        );
        assert!(ours.get("cmd:b").is_some());
    }

    #[test]
    fn the_bonus_grows_with_use_and_recency_and_is_capped() {
        let now = 1_000_000_000;
        let fresh = Use {
            count: 1,
            last_ms: now,
        };
        let old = Use {
            count: 1,
            last_ms: now - 30 * 24 * 3_600_000,
        };
        assert!(bonus(Some(fresh), now) > bonus(Some(old), now));
        assert_eq!(bonus(None, now), 0);
        let heavy = Use {
            count: 1_000,
            last_ms: now,
        };
        assert_eq!(bonus(Some(heavy), now), 60);
    }

    #[test]
    fn an_older_save_that_lands_last_keeps_the_later_choice() {
        let dir = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let path = path_in(dir.path());
        let mut older = Usage::default();
        older.record(command_key("a"), 10);
        let mut newer = older.clone();
        newer.record(session_key("b"), 20);
        newer.write(&path).unwrap_or_else(|error| panic!("{error}"));
        older.write(&path).unwrap_or_else(|error| panic!("{error}"));
        let file = Usage::read(&path);
        assert!(
            file.get(&session_key("b")).is_some(),
            "the later choice is gone from the file"
        );
        assert!(file.get(&command_key("a")).is_some());
    }

    #[test]
    fn a_written_file_is_read_back() {
        let dir = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let path = path_in(dir.path());
        let mut usage = Usage::default();
        usage.record(session_key("s9"), 5);
        usage.write(&path).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(Usage::read(&path), usage);
        assert!(Usage::read(&dir.path().join("missing.json")).is_empty());
    }
}
