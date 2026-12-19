//! Which projects of the overview are opened, and whether hidden folders
//! are listed, kept between runs next to the window's own layout
//! (`<data>/window/sidebar.json`).
//!
//! The file is read once after the first frame, in the background; until
//! it is in, nothing is written, so a window that starts never writes over
//! what it is about to put back. A toggle the user makes before it arrives
//! wins over the file.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use navak_core::model::ProjectId;

/// The largest file that is read: a list of project ids.
const MAX_BYTES: u64 = 64 << 10;

/// The file in the data folder `data_dir`.
pub fn path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("window").join("sidebar.json")
}

/// What the file keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    /// The overview's opened projects.
    pub expanded: HashSet<ProjectId>,
    /// The hidden folders are listed (off by default).
    pub show_hidden: bool,
}

/// The bytes that keep `kept`:
/// `{"expanded":[ids ascending],"show_hidden":false}`.
pub fn encode(kept: &Kept) -> Vec<u8> {
    let mut ids: Vec<i64> = kept.expanded.iter().map(|id| id.0).collect();
    ids.sort_unstable();
    serde_json::to_vec(&serde_json::json!({ "expanded": ids, "show_hidden": kept.show_hidden }))
        .unwrap_or_default()
}

/// What `bytes` keep; the defaults for a file that is not ours.
pub fn decode(bytes: &[u8]) -> Kept {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Kept::default();
    };
    let show_hidden = value
        .get("show_hidden")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let expanded = value
        .get("expanded")
        .and_then(serde_json::Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(serde_json::Value::as_i64)
                .map(ProjectId)
                .collect()
        })
        .unwrap_or_default();
    Kept {
        expanded,
        show_hidden,
    }
}

/// Reads the file; `None` when there is none or it is too large. Blocks.
pub fn read(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_BYTES).then_some(bytes)
}

/// Where the saved state stands.
#[derive(Debug, Default)]
pub struct Keep {
    path: Option<PathBuf>,
    /// The file was read (or there is none): changes are saved from now on.
    read: bool,
    /// The user opened or folded a project before the file arrived.
    touched: bool,
}

impl Keep {
    /// Starts with the file at `path`, or keeps nothing without a data
    /// folder.
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            read: path.is_none(),
            path,
            touched: false,
        }
    }

    /// The file to read, once.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The file's bytes arrived: what to put back, unless the user already
    /// chose.
    pub fn arrived(&mut self, bytes: Option<Vec<u8>>) -> Option<Kept> {
        let first = !self.read;
        self.read = true;
        (first && !self.touched).then(|| bytes.map(|bytes| decode(&bytes)).unwrap_or_default())
    }

    /// The user opened or folded a project or flipped the hidden folders:
    /// the bytes to write and where, once the file was read.
    pub fn changed(&mut self, kept: &Kept) -> Option<(PathBuf, Vec<u8>)> {
        self.touched = true;
        if !self.read {
            return None;
        }
        Some((self.path.clone()?, encode(kept)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[i64]) -> Kept {
        Kept {
            expanded: ids.iter().copied().map(ProjectId).collect(),
            show_hidden: false,
        }
    }

    #[test]
    fn opened_projects_should_survive_a_round_trip() {
        let kept = set(&[3, 1]);
        assert_eq!(decode(&encode(&kept)), kept);
        assert_eq!(encode(&kept), br#"{"expanded":[1,3],"show_hidden":false}"#);
        assert_eq!(decode(b"not json"), Kept::default());
    }

    #[test]
    fn the_hidden_folders_switch_should_be_kept_and_off_in_an_older_file() {
        let kept = Kept {
            show_hidden: true,
            ..set(&[2])
        };
        assert_eq!(decode(&encode(&kept)), kept);
        assert!(!decode(br#"{"expanded":[2]}"#).show_hidden);
    }

    #[test]
    fn nothing_should_be_written_before_the_file_was_read() {
        let mut keep = Keep::new(Some(PathBuf::from("sidebar.json")));
        assert!(keep.changed(&set(&[1])).is_none());
        assert_eq!(
            keep.arrived(Some(encode(&set(&[2])))),
            None,
            "the user chose first"
        );
        assert!(keep.changed(&set(&[1])).is_some());
    }

    #[test]
    fn the_file_should_open_its_projects_when_the_user_has_not_chosen() {
        let mut keep = Keep::new(Some(PathBuf::from("sidebar.json")));
        assert_eq!(
            keep.arrived(Some(encode(&set(&[2, 5])))),
            Some(set(&[2, 5]))
        );
        assert_eq!(keep.arrived(None), None, "read once");
    }

    #[test]
    fn without_a_data_folder_nothing_is_kept() {
        let mut keep = Keep::new(None);
        assert!(keep.path().is_none());
        assert!(keep.changed(&set(&[1])).is_none());
    }
}
