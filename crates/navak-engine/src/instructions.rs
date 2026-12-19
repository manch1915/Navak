//! `instructions.*`: read and replace an agent's instruction file (`CLAUDE.md`,
//! `AGENTS.md`) in a session's project folder or in the agent's global folder.
//!
//! The client names only the file and the place; the path is built here from what the
//! engine already knows (the session's `cwd`, the agents' settings folders), so no call
//! can reach any other file. A write goes to a temporary file beside the target and is
//! renamed over it; the previous text is copied to `<name>.bak` first. A file that is a
//! link is refused: replacing it would cut the link.

use std::path::{Path, PathBuf};

use navak_ipc::{
    ErrorCode, InstructionsFile, InstructionsView, InstructionsWritten, MAX_INSTRUCTIONS_BYTES,
    RpcError,
};
use sha2::{Digest as _, Sha256};

/// The file `file` in `folder`, which must be an existing folder.
pub(crate) fn file_in(folder: &Path, file: InstructionsFile) -> Result<PathBuf, RpcError> {
    if !folder.is_absolute() {
        return Err(RpcError::bad_request("the folder is not an absolute path"));
    }
    Ok(folder.join(file.file_name()))
}

fn fingerprint(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn io_error(what: &str, path: &Path, err: &std::io::Error) -> RpcError {
    RpcError::new(
        ErrorCode::Unavailable,
        format!("cannot {what} {}: {err}", path.display()),
    )
}

/// Refuses a link, or anything that is not a plain file, at `path`.
fn plain_or_missing(path: &Path) -> Result<bool, RpcError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || reparse_point(&meta) => {
            Err(RpcError::bad_request(format!(
                "{} is a link; edit the file it points at",
                path.display()
            )))
        }
        Ok(meta) if !meta.is_file() => Err(RpcError::bad_request(format!(
            "{} is not a file",
            path.display()
        ))),
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(io_error("read", path, &err)),
    }
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, RpcError> {
    if !plain_or_missing(path)? {
        return Ok(None);
    }
    let bytes = std::fs::read(path).map_err(|e| io_error("read", path, &e))?;
    if bytes.len() > MAX_INSTRUCTIONS_BYTES {
        return Err(RpcError::new(
            ErrorCode::TooLarge,
            format!("{} is larger than 1 MiB", path.display()),
        ));
    }
    Ok(Some(bytes))
}

/// `instructions.read` of `path`. Blocks: run it off the runtime.
pub(crate) fn read(path: &Path) -> Result<InstructionsView, RpcError> {
    let shown = path.display().to_string();
    match read_bytes(path)? {
        None => Ok(InstructionsView {
            path: shown,
            exists: false,
            text: String::new(),
            fingerprint: String::new(),
        }),
        Some(bytes) => {
            let fingerprint = fingerprint(&bytes);
            let text = String::from_utf8(bytes)
                .map_err(|_| RpcError::bad_request(format!("{shown} is not UTF-8 text")))?;
            Ok(InstructionsView {
                path: shown,
                exists: true,
                text,
                fingerprint,
            })
        }
    }
}

/// `instructions.write` of `text` to `path`, when the file still has the fingerprint
/// `base` (empty: it did not exist). `create_folder` makes a missing folder first (the
/// agent's global folder); a project folder must exist. Blocks: run it off the runtime.
pub(crate) fn write(
    path: &Path,
    text: &str,
    base: &str,
    create_folder: bool,
) -> Result<InstructionsWritten, RpcError> {
    if text.len() > MAX_INSTRUCTIONS_BYTES {
        return Err(RpcError::new(
            ErrorCode::TooLarge,
            "the text is larger than 1 MiB",
        ));
    }
    let folder = path
        .parent()
        .ok_or_else(|| RpcError::bad_request("the file has no folder"))?;
    if !folder.is_dir() {
        if create_folder {
            std::fs::create_dir_all(folder).map_err(|e| io_error("create", folder, &e))?;
        } else {
            return Err(RpcError::not_found(format!(
                "the folder {} does not exist",
                folder.display()
            )));
        }
    }
    let current = read_bytes(path)?;
    if shares_its_data(path)? {
        return Err(RpcError::bad_request(format!(
            "{} has another name (a hard link); edit it where it lives",
            path.display()
        )));
    }
    let now = current.as_deref().map(fingerprint).unwrap_or_default();
    if now != base {
        return Err(RpcError::new(
            ErrorCode::Changed,
            format!("{} changed since it was read", path.display()),
        ));
    }
    let backup = match &current {
        Some(bytes) => {
            let mut name = path.as_os_str().to_owned();
            name.push(".bak");
            let backup = PathBuf::from(name);
            if plain_or_missing(&backup).is_err() || shares_its_data(&backup)? {
                return Err(RpcError::bad_request(format!(
                    "{} is not a plain file",
                    backup.display()
                )));
            }
            replace_with(&backup, bytes)?;
            Some(backup.display().to_string())
        }
        None => None,
    };
    replace_with(path, text.as_bytes())?;
    Ok(InstructionsWritten {
        path: path.display().to_string(),
        fingerprint: fingerprint(text.as_bytes()),
        backup,
    })
}

/// `FILE_ATTRIBUTE_REPARSE_POINT`: a junction, a symbolic link or another redirection.
const REPARSE_POINT: u32 = 0x400;

#[cfg(windows)]
fn reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    meta.file_attributes() & REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Whether the file at `path` has another name (a hard link): written in place, the
/// other path would change too. A missing file shares nothing.
fn shares_its_data(path: &Path) -> Result<bool, RpcError> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(io_error("read", path, &err)),
    };
    #[cfg(windows)]
    let links = navak_win::file_links::link_count(&file)
        .map_err(|e| RpcError::internal(format!("{}: {e}", path.display())))?;
    #[cfg(unix)]
    let links = {
        use std::os::unix::fs::MetadataExt as _;
        file.metadata()
            .map_err(|e| io_error("read", path, &e))?
            .nlink()
    };
    #[cfg(not(any(windows, unix)))]
    let links = 1;
    Ok(links > 1)
}

/// Puts `bytes` at `path` by a new file of a random name beside it, created fresh (never an
/// existing file or a link planted under that name), then renamed over `path`: a link at
/// `path` is replaced, never written through.
fn replace_with(path: &Path, bytes: &[u8]) -> Result<(), RpcError> {
    use std::io::Write as _;
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}.navak-tmp", uuid::Uuid::new_v4().simple()));
    let temp = PathBuf::from(temp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| io_error("write", &temp, &e))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(io_error("write", &temp, &err));
    }
    if let Err(err) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(io_error("replace", path, &err));
    }
    Ok(())
}
#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn a_write_keeps_the_old_text_and_refuses_a_stale_base() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_in(dir.path(), InstructionsFile::ClaudeMd).unwrap();
        let first = read(&path).unwrap();
        assert!(!first.exists);
        let written = write(&path, "one\n", &first.fingerprint, false).unwrap();
        assert_eq!(written.backup, None);
        let second = read(&path).unwrap();
        assert_eq!(second.text, "one\n");
        assert_eq!(second.fingerprint, written.fingerprint);
        // A write from the old read is refused; nothing changes.
        let stale = write(&path, "two\n", "", false).unwrap_err();
        assert_eq!(stale.code, ErrorCode::Changed);
        let done = write(&path, "two\n", &second.fingerprint, false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
        let backup = done.backup.unwrap();
        assert_eq!(std::fs::read_to_string(backup).unwrap(), "one\n");
    }

    #[test]
    fn a_write_should_never_go_through_a_hard_link_at_the_temp_or_backup_name() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.txt");
        std::fs::write(&outside, "keep").unwrap();
        let path = file_in(dir.path(), InstructionsFile::ClaudeMd).unwrap();
        std::fs::write(&path, "one\n").unwrap();
        let mut temp = path.as_os_str().to_owned();
        temp.push(".navak-tmp");
        std::fs::hard_link(&outside, PathBuf::from(temp)).unwrap();

        let base = read(&path).unwrap().fingerprint;
        let written = write(&path, "two\n", &base, false).unwrap();
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");

        let backup = PathBuf::from(written.backup.unwrap());
        std::fs::remove_file(&backup).unwrap();
        std::fs::hard_link(&outside, &backup).unwrap();
        let refused = write(&path, "three\n", &written.fingerprint, false).unwrap_err();
        assert_eq!(refused.code, ErrorCode::BadRequest);
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
    }
}
