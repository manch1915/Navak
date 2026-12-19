//! Confirmation from the engine that it pinned this browser in its private job.
use std::cell::Cell;
use std::io::ErrorKind;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, ensure};

pub(super) struct ManagedLease {
    dir: PathBuf,
    nonce: String,
    acknowledged: Cell<bool>,
}

fn hex_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl ManagedLease {
    pub(super) fn from_env(data: &Path) -> Result<Option<Self>> {
        let Some(value) = std::env::var_os("NAVAK_ARTIFACT_ENGINE_CLEANUP") else {
            return Ok(None);
        };
        let nonce = value
            .to_str()
            .filter(|s| hex_id(s))
            .context("invalid renderer request id")?;
        let dir = std::env::temp_dir().canonicalize()?;
        let base = data.join("artifacts/renderer-temp-v1").canonicalize()?;
        let run = dir
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("run-"));
        ensure!(
            dir.parent() == Some(base.as_path()) && run.is_some_and(hex_id),
            "expected an engine renderer lease"
        );
        Ok(Some(Self {
            dir,
            nonce: nonce.to_owned(),
            acknowledged: Cell::new(false),
        }))
    }

    pub(super) fn confirm_browser(&self, pid: u32, deadline: Instant) -> Result<()> {
        let name = self.dir.join(format!("browser-{}-{pid}.ack", self.nonce));
        super::announce_browser(pid)?;
        loop {
            match std::fs::symlink_metadata(&name) {
                Ok(meta) => {
                    ensure!(
                        meta.is_file() && meta.len() == 0 && meta.file_attributes() & 0x400 == 0,
                        "unexpected renderer confirmation"
                    );
                    self.acknowledged.set(true);
                    return Ok(());
                }
                Err(err) if err.kind() == ErrorKind::NotFound => super::view::pump(deadline)?,
                Err(err) => return Err(err.into()),
            }
        }
    }

    pub(super) fn acknowledged(&self) -> bool {
        self.acknowledged.get()
    }
}
