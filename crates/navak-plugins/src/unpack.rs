//! Writing a verified package to disk.
//!
//! The files go into a fresh temporary folder inside the plugins folder (same volume), each
//! created new, so nothing already on disk is written through. The finished folder is renamed
//! into place. An older version is moved aside first. If the new version cannot be placed,
//! the old one is restored or its recovery path is returned. A plugin's own data lives
//! outside its code folder, so replacing the code keeps the data.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::package::{PackageEntry, VerifiedPackage};
use crate::paths::check_relative_path;

/// Why writing a plugin failed.
#[derive(Debug, thiserror::Error)]
pub enum UnpackError {
    /// A file or folder could not be created, renamed or removed.
    #[error("{path}: {source}")]
    Io {
        /// The file or folder.
        path: PathBuf,
        /// What the system said.
        #[source]
        source: std::io::Error,
    },
    /// The plugin folder exists and is a link or junction; it is not replaced through.
    #[error("{0} is a link; remove it by hand")]
    LinkedTarget(PathBuf),
    /// Both publishing and restoring failed. The previous version is kept for recovery.
    #[error(
        "could not publish to {target}: {publish}. Could not restore the previous version: {restore}. Recover it from {backup}"
    )]
    RestoreFailed {
        /// Where the plugin belongs.
        target: PathBuf,
        /// Folder containing the previous version.
        backup: PathBuf,
        /// Error publishing the staged version.
        #[source]
        publish: std::io::Error,
        /// Error putting the previous version back.
        restore: std::io::Error,
    },
    /// An entry path was refused while staging the files.
    #[error("unsafe path {0:?}")]
    UnsafePath(String),
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> UnpackError + '_ {
    move |source| UnpackError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Writes `package` to `<plugins_root>/<id>` and returns that folder. An installed version
/// of the same plugin is replaced.
///
/// # Errors
/// [`UnpackError::RestoreFailed`] gives the recovery location if the previous version
/// could not be returned to its original path.
pub fn install_files(
    package: &VerifiedPackage,
    plugins_root: &Path,
) -> Result<PathBuf, UnpackError> {
    std::fs::create_dir_all(plugins_root).map_err(io(plugins_root))?;
    let target = plugins_root.join(&package.manifest().id);
    if let Ok(meta) = std::fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        return Err(UnpackError::LinkedTarget(target));
    }
    let staging = stage_entries(package.entries(), plugins_root)?;
    place(&target, plugins_root, || {
        std::fs::rename(staging.path(), &target)
    })?;
    Ok(target)
}

fn stage_entries(
    entries: &[PackageEntry],
    plugins_root: &Path,
) -> Result<tempfile::TempDir, UnpackError> {
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(plugins_root)
        .map_err(io(plugins_root))?;
    for entry in entries {
        let parts = check_relative_path(&entry.path)
            .map_err(|_| UnpackError::UnsafePath(entry.path.clone()))?;
        let mut dest = staging.path().to_path_buf();
        for part in parts {
            dest.push(part);
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(io(parent))?;
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(io(&dest))?;
        file.write_all(&entry.bytes).map_err(io(&dest))?;
        file.sync_all().map_err(io(&dest))?;
    }
    Ok(staging)
}

fn place(
    target: &Path,
    root: &Path,
    publish: impl FnOnce() -> std::io::Result<()>,
) -> Result<(), UnpackError> {
    match std::fs::symlink_metadata(target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return publish().map_err(io(target));
        }
        Err(error) => return Err(io(target)(error)),
        Ok(_) => {}
    }
    let aside = tempfile::Builder::new()
        .prefix(".old-")
        .tempdir_in(root)
        .map_err(io(root))?;
    let old = aside.path().join("plugin");
    std::fs::rename(target, &old).map_err(io(target))?;
    if let Err(publish) = publish() {
        // A failed publisher can leave a file at the destination. Preserve both copies.
        let restore = match std::fs::symlink_metadata(target) {
            Ok(_) => Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "the installation path is occupied",
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::rename(&old, target)
            }
            Err(error) => Err(error),
        };
        if let Err(restore) = restore {
            let _ = aside.keep();
            return Err(UnpackError::RestoreFailed {
                target: target.to_path_buf(),
                backup: old,
                publish,
                restore,
            });
        }
        return Err(io(target)(publish));
    }
    // `aside` is removed with the old version when it drops.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{MANIFEST_FILE, WASM_FILE};
    use crate::package::tests::{build, good_package, trusted};
    use crate::package::{PackageLimits, verify_package};
    use navak_update::testing::TestKey;

    fn verify(bytes: &[u8], key: &TestKey) -> VerifiedPackage {
        verify_package(bytes, &trusted("acme", key), &PackageLimits::default()).unwrap()
    }

    fn package() -> VerifiedPackage {
        let key = TestKey::generate().unwrap();
        verify(&good_package(&key), &key)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn files_land_in_the_plugin_folder_and_nothing_else_remains() {
        let root = tempfile::tempdir().unwrap();
        let pkg = package();
        let dir = install_files(&pkg, root.path()).unwrap();
        assert_eq!(dir, root.path().join("hello"));
        assert_eq!(names(root.path()), ["hello"]);
        assert_eq!(names(&dir), ["assets", "plugin.toml", "plugin.wasm"]);
        assert_eq!(
            std::fs::read(dir.join("assets/icon.svg")).unwrap(),
            b"<svg/>"
        );
    }

    #[test]
    fn a_new_version_replaces_the_old_one() {
        let root = tempfile::tempdir().unwrap();
        let key = TestKey::generate().unwrap();
        let first = verify(&good_package(&key), &key);
        let dir = install_files(&first, root.path()).unwrap();
        std::fs::write(dir.join("stale.txt"), b"old").unwrap();
        let mut manifest = first.manifest().clone();
        manifest.version = semver::Version::new(0, 2, 0);
        let manifest = toml::to_string(&manifest).unwrap();
        let wasm = b"\0asm\x0d\0\x01\0second component";
        let second = build(
            &key,
            &[(MANIFEST_FILE, manifest.as_bytes()), (WASM_FILE, wasm)],
        );
        install_files(&verify(&second, &key), root.path()).unwrap();
        assert_eq!(names(&dir), ["plugin.toml", "plugin.wasm"]);
        assert_eq!(
            std::fs::read_to_string(dir.join(MANIFEST_FILE)).unwrap(),
            manifest
        );
        assert_eq!(std::fs::read(dir.join(WASM_FILE)).unwrap(), wasm);
        assert_eq!(names(root.path()), ["hello"]);
    }

    #[test]
    fn a_failed_write_leaves_the_old_version() {
        let root = tempfile::tempdir().unwrap();
        let pkg = package();
        let dir = install_files(&pkg, root.path()).unwrap();
        // Two entries with the same path: the second create_new fails mid-way.
        let mut entries = pkg.entries().to_vec();
        entries.push(PackageEntry {
            path: "plugin.wasm".into(),
            bytes: b"again".to_vec(),
        });
        assert!(matches!(
            stage_entries(&entries, root.path()),
            Err(UnpackError::Io { .. })
        ));
        assert_eq!(names(root.path()), ["hello"]);
        assert_eq!(names(&dir), ["assets", "plugin.toml", "plugin.wasm"]);
    }

    #[test]
    fn a_failed_publish_restores_the_previous_version() {
        let root = tempfile::tempdir().unwrap();
        let dir = install_files(&package(), root.path()).unwrap();
        let result = place(&dir, root.path(), || {
            std::fs::rename(root.path().join("missing"), &dir)
        });
        assert!(matches!(result, Err(UnpackError::Io { .. })));
        assert_eq!(names(root.path()), ["hello"]);
        assert_eq!(
            std::fs::read(dir.join("assets/icon.svg")).unwrap(),
            b"<svg/>"
        );
    }

    #[test]
    fn a_failed_publish_and_restore_preserves_the_previous_version() {
        let root = tempfile::tempdir().unwrap();
        let previous = package();
        let target = install_files(&previous, root.path()).unwrap();
        let err = place(&target, root.path(), || {
            // A new occupant prevents the old directory from returning to its path.
            std::fs::write(&target, b"occupied").unwrap();
            std::fs::rename(root.path().join("missing"), &target)
        })
        .unwrap_err();
        let message = err.to_string();
        let UnpackError::RestoreFailed {
            target: destination,
            backup,
            publish,
            restore,
        } = err
        else {
            panic!("missing recovery information: {message}");
        };
        assert_eq!(destination, target);
        for entry in previous.entries() {
            assert_eq!(
                std::fs::read(backup.join(&entry.path)).unwrap(),
                entry.bytes
            );
        }
        assert!(message.contains(&*backup.to_string_lossy()));
        assert!(message.contains(&publish.to_string()));
        assert!(message.contains(&restore.to_string()));
        assert_eq!(std::fs::read(&target).unwrap(), b"occupied");
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_in_place_of_the_plugin_folder_is_not_written_through() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let link = root.path().join("hello");
        // `mklink /J` needs no privilege, unlike a directory symlink.
        let status = navak_win::spawn::command("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(&link)
            .arg(elsewhere.path())
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(matches!(
            install_files(&package(), root.path()),
            Err(UnpackError::LinkedTarget(_))
        ));
        assert!(names(elsewhere.path()).is_empty());
        std::fs::remove_dir(&link).unwrap();
    }

    #[test]
    fn staging_refuses_a_path_that_leaves_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let entries = [PackageEntry {
            path: "../escape.txt".into(),
            bytes: b"x".to_vec(),
        }];
        assert!(matches!(
            stage_entries(&entries, root.path()),
            Err(UnpackError::UnsafePath(_))
        ));
        assert!(names(root.path()).is_empty());
    }
}
