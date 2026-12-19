use std::io::Write;
use std::path::{Component, Path, PathBuf};

use crate::{ArtifactError, Result};

/// What to write when exporting a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    /// The source exactly as stored (`.html`, `.md`, `.mmd`).
    Source,
    /// The display page: full HTML with the policy inside, viewable without Navak.
    Page,
}

/// Names Windows reserves in every folder, with or without an extension.
const RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Writes `bytes` to `relative` inside the folder `dir` the owner picked.
///
/// `relative` may name a file in a subfolder that already exists, but never leaves `dir`:
/// absolute paths, drive prefixes, `..`, alternate data streams (`name:stream`), reserved device
/// names and links pointing elsewhere are refused. An existing file is replaced only with
/// `overwrite`; without it the write is atomic and fails if the name was taken meanwhile.
pub fn export_file(dir: &Path, relative: &str, bytes: &[u8], overwrite: bool) -> Result<PathBuf> {
    let relative_path = Path::new(relative);
    let mut parts: Vec<&str> = Vec::new();
    for component in relative_path.components() {
        match component {
            Component::Normal(part) => {
                let part = part
                    .to_str()
                    .ok_or(ArtifactError::ExportPath("name is not valid text"))?;
                check_name(part)?;
                parts.push(part);
            }
            Component::ParentDir => return Err(ArtifactError::ExportPath("'..' is not allowed")),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => {
                return Err(ArtifactError::ExportPath(
                    "path must be relative to the folder",
                ));
            }
        }
    }
    let Some((file_name, folders)) = parts.split_last() else {
        return Err(ArtifactError::ExportPath("file name is empty"));
    };

    let root = dir.canonicalize()?;
    let mut parent = root.clone();
    for folder in folders {
        parent.push(folder);
    }
    // Canonicalising after joining resolves links and junctions; a subfolder that points outside
    // the chosen folder shows up here as a prefix mismatch.
    let parent = parent.canonicalize()?;
    if !parent.starts_with(&root) {
        return Err(ArtifactError::ExportPath("path leaves the chosen folder"));
    }
    let target = parent.join(file_name);
    match std::fs::symlink_metadata(&target) {
        Ok(meta) if meta.file_type().is_symlink() || meta.is_dir() => {
            return Err(ArtifactError::ExportPath("target is a folder or a link"));
        }
        Ok(_) if !overwrite => return Err(ArtifactError::Exists(target)),
        _ => {}
    }

    let mut temp = tempfile::NamedTempFile::new_in(&parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    if overwrite {
        temp.persist(&target)
            .map_err(|e| ArtifactError::Io(e.error))?;
    } else {
        temp.persist_noclobber(&target).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                ArtifactError::Exists(target.clone())
            } else {
                ArtifactError::Io(e.error)
            }
        })?;
    }
    Ok(target)
}

fn check_name(part: &str) -> Result<()> {
    if part.is_empty() || part.len() > 200 {
        return Err(ArtifactError::ExportPath("name is empty or too long"));
    }
    if part
        .chars()
        .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err(ArtifactError::ExportPath(
            "name has a character Windows refuses",
        ));
    }
    if part.ends_with(['.', ' ']) {
        return Err(ArtifactError::ExportPath("name ends with a dot or a space"));
    }
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_lowercase();
    if RESERVED.contains(&stem.as_str()) {
        return Err(ArtifactError::ExportPath("name is reserved by Windows"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_path_with_parent_dir_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("inner");
        std::fs::create_dir(&inner).unwrap();
        for bad in ["../x.html", "..\\x.html", "a/../../x.html", "sub/..", ".."] {
            let err = export_file(&inner, bad, b"x", false);
            assert!(
                matches!(err, Err(ArtifactError::ExportPath(_))),
                "{bad}: {err:?}"
            );
        }
        assert!(!dir.path().join("x.html").exists());
    }

    #[test]
    fn absolute_drive_stream_and_reserved_names_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let absolute = dir.path().join("abs.html");
        let absolute = absolute.to_string_lossy().into_owned();
        for bad in [
            absolute.as_str(),
            "C:x.html",
            "\\x.html",
            "/x.html",
            "\\\\server\\share\\x.html",
            "a.html:stream",
            "CON",
            "nul.html",
            "Lpt1.txt",
            "name.",
            "name ",
            "",
            "./",
            "a*b.html",
        ] {
            let err = export_file(dir.path(), bad, b"x", false);
            assert!(
                matches!(err, Err(ArtifactError::ExportPath(_))),
                "{bad:?}: {err:?}"
            );
        }
    }

    #[test]
    fn existing_file_is_kept_without_the_flag_and_replaced_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let first = export_file(dir.path(), "page.html", b"one", false).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        let again = export_file(dir.path(), "page.html", b"two", false);
        assert!(matches!(again, Err(ArtifactError::Exists(_))), "{again:?}");
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        export_file(dir.path(), "page.html", b"two", true).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"two");
        // No temporary files left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn existing_subfolder_is_allowed_missing_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("docs")).unwrap();
        let path = export_file(dir.path(), "docs/./note.md", b"# x", false).unwrap();
        assert!(path.ends_with("note.md"));
        assert!(path.starts_with(dir.path().canonicalize().unwrap()));
        assert!(matches!(
            export_file(dir.path(), "missing/note.md", b"x", false),
            Err(ArtifactError::Io(_))
        ));
    }

    #[test]
    fn folder_as_target_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("taken")).unwrap();
        assert!(matches!(
            export_file(dir.path(), "taken", b"x", true),
            Err(ArtifactError::ExportPath(_))
        ));
    }
}
