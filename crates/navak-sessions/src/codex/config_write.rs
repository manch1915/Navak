//! The owner's own edits of Codex's user `config.toml`, written by Codex itself.
//!
//! A short-lived `codex app-server` reads the user layer (`config/read`: its file and
//! version), the file is copied aside (the newest [`KEPT_BACKUPS`] copies are kept), and
//! Codex writes the edits with `config/batchWrite` and that version as `expectedVersion`:
//! a file someone changed between the read and the write is refused by Codex, and Navak
//! says so. When the write fails for another reason, the file still has the version read and
//! is no longer what the copy holds, the copy is put back. The copy is kept on every error.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{AgentError, BoxFuture, CodexSpawner, READ_TIMEOUT, Requester, with_short_process};

/// Copies of `config.toml` kept beside it.
pub const KEPT_BACKUPS: usize = 5;

/// What a backup's name starts with, after the file's own name.
const BACKUP_INFIX: &str = ".navak-";

/// What `write_config` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWritten {
    /// The file Codex wrote.
    pub file: PathBuf,
    /// Its version after the write.
    pub version: String,
    /// The copy of the file as it was; `None` when there was no file yet.
    pub backup: Option<PathBuf>,
    /// A layer above the user's still sets one of the keys (`okOverridden`).
    pub overridden: bool,
}

/// Why `write_config` did not write.
#[derive(Debug, thiserror::Error)]
pub enum ConfigWriteError {
    /// The file changed between Navak's read and Codex's write; nothing was written.
    #[error("Codex's config.toml changed while it was being written; read it again and retry")]
    Conflict,
    /// Codex did not answer the write in time: it may or may not have been made. The copy
    /// of the file as it was is kept.
    #[error(
        "Codex did not answer in time; config.toml may or may not have been changed (a copy of it as it was is kept)"
    )]
    OutcomeUnknown,
    /// Codex has no user configuration file to write.
    #[error("Codex names no user configuration file")]
    NoUserFile,
    /// The copy of the file could not be made; nothing was written.
    #[error("the copy of config.toml could not be made: {0}")]
    Backup(std::io::Error),
    /// Codex could not be asked or refused the write.
    #[error(transparent)]
    Agent(#[from] AgentError),
}

impl CodexSpawner {
    /// Writes `edits` (`{keyPath, value, mergeStrategy}` objects, Codex's own shape) into the
    /// user `config.toml` of the Codex at `home` (`None`: the user's own `CODEX_HOME`).
    pub fn write_config(
        &self,
        cwd: PathBuf,
        home: Option<PathBuf>,
        edits: Vec<Value>,
    ) -> BoxFuture<'static, Result<ConfigWritten, ConfigWriteError>> {
        let options = self.reader_options(cwd, home.as_deref());
        Box::pin(async move {
            with_short_process(&options, |requester| async move {
                Ok(write(&requester, edits).await)
            })
            .await?
        })
    }
}

/// The user layer's file and version.
async fn user_layer(requester: &Requester) -> Result<(PathBuf, String), ConfigWriteError> {
    let answer = requester
        .request(
            "config/read",
            json!({ "includeLayers": true }),
            READ_TIMEOUT,
        )
        .await?;
    answer
        .get("layers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|layer| layer.pointer("/name/type").and_then(Value::as_str) == Some("user"))
        .and_then(|layer| {
            let file = layer.pointer("/name/file").and_then(Value::as_str)?;
            let version = layer.get("version").and_then(Value::as_str)?;
            Some((PathBuf::from(file), version.to_owned()))
        })
        .ok_or(ConfigWriteError::NoUserFile)
}

async fn write(
    requester: &Requester,
    edits: Vec<Value>,
) -> Result<ConfigWritten, ConfigWriteError> {
    let (file, version) = user_layer(requester).await?;
    let backup = if file.is_file() {
        Some(backup(&file).map_err(ConfigWriteError::Backup)?)
    } else {
        None
    };
    let written = requester
        .request(
            "config/batchWrite",
            json!({
                "edits": edits,
                "filePath": file.display().to_string(),
                "expectedVersion": version,
            }),
            READ_TIMEOUT,
        )
        .await;
    match written {
        Ok(answer) => Ok(ConfigWritten {
            version: answer
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            file: answer
                .get("filePath")
                .and_then(Value::as_str)
                .map_or(file, PathBuf::from),
            backup,
            overridden: answer.get("status").and_then(Value::as_str) == Some("okOverridden"),
        }),
        Err(err) => {
            let timed_out = matches!(err, AgentError::ControlTimeout);
            // Read again (not after a timeout: Codex may still be writing).
            let now = if timed_out {
                None
            } else {
                user_layer(requester).await.ok().map(|(_, v)| v)
            };
            Err(after_failed_write(
                err,
                &file,
                &version,
                now.as_deref(),
                backup.as_deref(),
            ))
        }
    }
}

/// What a failed `config/batchWrite` of `file` (read at `read`, now at `now` when Codex
/// said) means, and the only repair made: the copy goes back over the file only when Codex
/// says the file still has the version read, so nobody else's write is undone. The copy
/// itself is always kept.
fn after_failed_write(
    err: AgentError,
    file: &Path,
    read: &str,
    now: Option<&str>,
    backup: Option<&Path>,
) -> ConfigWriteError {
    if matches!(err, AgentError::ControlTimeout) {
        // Codex did not answer in time: the write may or may not have landed.
        return ConfigWriteError::OutcomeUnknown;
    }
    match now {
        Some(now) if now != read => ConfigWriteError::Conflict,
        Some(_) => {
            if let Some(copy) = backup {
                restore_if_changed(file, copy);
            }
            ConfigWriteError::Agent(err)
        }
        None => ConfigWriteError::Agent(err),
    }
}

/// Copies `file` to `<file>.navak-<unix ms>.bak` and removes all but the newest
/// [`KEPT_BACKUPS`] such copies.
fn backup(file: &Path) -> std::io::Result<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".to_owned());
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    // Zero-padded time, then a counter for copies within one millisecond: names sort in
    // time order.
    let mut n = 0_u32;
    let mut copy = dir.join(format!("{name}{BACKUP_INFIX}{stamp:020}-{n:03}.bak"));
    while copy.exists() {
        n += 1;
        copy = dir.join(format!("{name}{BACKUP_INFIX}{stamp:020}-{n:03}.bak"));
    }
    std::fs::copy(file, &copy)?;
    let prefix = format!("{name}{BACKUP_INFIX}");
    let mut copies: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".bak"))
        })
        .collect();
    copies.sort();
    let extra = copies.len().saturating_sub(KEPT_BACKUPS);
    for old in copies.into_iter().take(extra) {
        let _ = std::fs::remove_file(old);
    }
    Ok(copy)
}

/// Puts `copy` back over `file` when they differ.
fn restore_if_changed(file: &Path, copy: &Path) {
    let same = matches!(
        (std::fs::read(file), std::fs::read(copy)),
        (Ok(a), Ok(b)) if a == b
    );
    if !same && let Err(err) = std::fs::copy(copy, file) {
        tracing::warn!(kind = ?err.kind(), "the copy of Codex's config.toml could not be put back");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backups_should_keep_the_newest_five() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "model = \"a\"\n").unwrap();
        let made: Vec<PathBuf> = (0..7).map(|_| backup(&file).unwrap()).collect();
        let mut left: Vec<PathBuf> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p != &file)
            .collect();
        left.sort();

        assert_eq!(left, made[2..]);
    }

    #[test]
    fn a_failed_write_should_keep_the_copy_and_never_restore_over_another_version() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "model = \"a\"\n").unwrap();
        let copy = backup(&file).unwrap();
        // Someone else wrote meanwhile.
        std::fs::write(&file, "model = \"theirs\"\n").unwrap();

        let timed_out =
            after_failed_write(AgentError::ControlTimeout, &file, "v1", None, Some(&copy));
        let conflict = after_failed_write(
            AgentError::SessionClosed,
            &file,
            "v1",
            Some("v2"),
            Some(&copy),
        );
        let unknown = after_failed_write(AgentError::SessionClosed, &file, "v1", None, Some(&copy));

        assert!(
            matches!(timed_out, ConfigWriteError::OutcomeUnknown),
            "{timed_out:?}"
        );
        assert!(
            matches!(conflict, ConfigWriteError::Conflict),
            "{conflict:?}"
        );
        assert!(matches!(unknown, ConfigWriteError::Agent(_)), "{unknown:?}");
        assert!(copy.is_file(), "the copy is kept");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "model = \"theirs\"\n"
        );
    }
}
