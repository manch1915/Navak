#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;

use navak_files::{RelPath, Root};

/// A temporary project with an empty `.git` directory, so git ignore rules apply.
pub fn project() -> (tempfile::TempDir, Root) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    let root = Root::new(dir.path()).unwrap();
    (dir, root)
}

pub fn rel(text: &str) -> RelPath {
    RelPath::parse(text).unwrap()
}

pub fn write(base: &Path, rel: &str, content: &[u8]) {
    let path = base.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

/// Denies the current user `rights` (an `icacls` rights list such as `(RD)`) on `path`
/// until the guard is dropped.
pub struct Deny {
    path: std::path::PathBuf,
    account: String,
}

pub fn deny(path: &Path, rights: &str) -> Deny {
    let account = format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap(),
        std::env::var("USERNAME").unwrap()
    );
    let status = navak_win::spawn::command("icacls")
        .arg(path)
        .arg("/deny")
        .arg(format!("{account}:{rights}"))
        .output()
        .unwrap();
    assert!(status.status.success(), "icacls /deny failed");
    Deny {
        path: path.to_path_buf(),
        account,
    }
}

impl Drop for Deny {
    fn drop(&mut self) {
        let _ = navak_win::spawn::command("icacls")
            .arg(&self.path)
            .arg("/remove:d")
            .arg(&self.account)
            .output();
    }
}
