//! Atomic publication of the detached signature.
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
mod linux_access;

/// Identity of the same open file from which the signing input is read.
pub(super) struct Input {
    path: PathBuf,
    handle: same_file::Handle,
}

impl Input {
    pub(super) fn open(path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            handle: same_file::Handle::from_file(File::open(path)?)?,
        })
    }

    pub(super) fn file(&self) -> &File {
        self.handle.as_file()
    }

    fn check(&self) -> std::io::Result<()> {
        if same_file::Handle::from_path(&self.path)? != self.handle {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a signing input was replaced",
            ));
        }
        Ok(())
    }
}

/// Follow a selected output link before replacing its target, including on its first write.
fn signature_destination(output: &Path) -> std::io::Result<PathBuf> {
    let mut path = output.to_owned();
    for _ in 0..64 {
        match std::fs::symlink_metadata(&path) {
            Ok(entry) if entry.file_type().is_symlink() => {
                let target = std::fs::read_link(&path)?;
                path = path.with_file_name(target);
            }
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(path),
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "too many symbolic links in the signature path",
    ))
}

/// Flush the complete detached signature before replacing the previous file.
pub(super) fn publish(
    input: &Input,
    output: &Path,
    key_file: Option<&Input>,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let destination = signature_destination(output)?;
    let existing = match OpenOptions::new().write(true).open(&destination) {
        Ok(existing) => {
            let handle = same_file::Handle::from_file(existing)?;
            for source in std::iter::once(input).chain(key_file) {
                if source.handle == handle {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        "signature output refers to the manifest or key file",
                    ));
                }
            }
            Some(handle)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".navak-signature-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // Keep staged replacements private until all bytes and access metadata are ready.
        let mode = if existing.is_some() { 0o600 } else { 0o666 };
        builder.permissions(std::fs::Permissions::from_mode(mode));
    }
    #[cfg(windows)]
    let mut staged = match &existing {
        Some(handle) => {
            let access = navak_win::file_access_copy::FileAccess::read(handle.as_file())?;
            let staged = builder.make_in(parent, |path| access.create(path))?;
            access.apply_inheritance(staged.as_file())?;
            staged
        }
        None => builder.tempfile_in(parent)?,
    };
    #[cfg(not(windows))]
    let mut staged = builder.tempfile_in(parent)?;
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    if let Some(handle) = &existing {
        staged
            .as_file()
            .set_permissions(handle.as_file().metadata()?.permissions())?;
    }
    staged.write_all(bytes)?;
    #[cfg(target_os = "linux")]
    if let Some(handle) = &existing {
        linux_access::preserve(handle.as_file(), staged.as_file())?;
    }
    #[cfg(target_os = "macos")]
    if let Some(handle) = &existing {
        navak_win::darwin_file_access::preserve(handle.as_file(), staged.as_file())?;
    }
    staged.as_file().sync_all()?;
    input.check()?;
    if let Some(key_file) = key_file {
        key_file.check()?;
    }
    commit(staged, &destination, existing)
}

fn commit(
    staged: tempfile::NamedTempFile,
    destination: &Path,
    previous: Option<same_file::Handle>,
) -> std::io::Result<()> {
    if let Some(expected) = previous {
        if same_file::Handle::from_path(destination)? != expected {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "another writer replaced the previous signature",
            ));
        }
        drop(expected);
        staged.persist(destination).map_err(|error| error.error)?;
    } else {
        staged
            .persist_noclobber(destination)
            .map_err(|error| error.error)?;
    }
    Ok(())
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn a_competing_first_publication_is_kept_whole() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("release.minisig");
        let mut staged = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        staged.write_all(b"second writer").unwrap();
        std::fs::write(&output, b"first writer").unwrap();
        assert_eq!(
            commit(staged, &output, None).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(output).unwrap(), b"first writer");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn replacement_of_an_open_input_cannot_publish_stale_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("manifest");
        let output = dir.path().join("signature");
        std::fs::write(&path, b"initial").unwrap();
        let input = Input::open(&path).unwrap();
        std::fs::rename(&path, dir.path().join("original")).unwrap();
        let mut held_contents = String::new();
        std::io::Read::read_to_string(&mut input.file(), &mut held_contents).unwrap();
        assert_eq!(held_contents, "initial");
        std::fs::write(&path, b"new input").unwrap();
        std::fs::write(&output, b"old signature").unwrap();
        assert!(publish(&input, &output, None, b"stale signature").is_err());
        assert_eq!(std::fs::read(output).unwrap(), b"old signature");
    }
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn signing_follows_a_relative_output_symlink_before_and_after_creation() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("manifest");
        let link = dir.path().join("public-signature");
        let target = dir.path().join("first.minisig");
        std::fs::write(&manifest, b"sample").unwrap();
        symlink("first.minisig", &link).unwrap();
        super::publish(
            &super::Input::open(&manifest).unwrap(),
            &link,
            None,
            b"first",
        )
        .unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o620)).unwrap();
        super::publish(
            &super::Input::open(&manifest).unwrap(),
            &link,
            None,
            b"second",
        )
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second");
        assert!(link.is_symlink());
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o620
        );
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    fn saved_acl(path: &Path) -> std::io::Result<Vec<u8>> {
        let saved = path.with_extension("acl");
        let status = navak_win::spawn::command("icacls")
            .arg(path)
            .arg("/save")
            .arg(&saved)
            .arg("/q")
            .output()?
            .status;
        if !status.success() {
            return Err(std::io::Error::other(format!(
                "icacls exited with {status}"
            )));
        }
        std::fs::read(saved)
    }

    #[test]
    fn replacement_preserves_inherited_and_protected_signature_acls() -> std::io::Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("manifest");
        let signature = dir.path().join("manifest.minisig");
        std::fs::write(&input, b"manifest").unwrap();
        publish(&Input::open(&input).unwrap(), &signature, None, b"first").unwrap();
        let inherited = saved_acl(&signature)?;
        publish(&Input::open(&input).unwrap(), &signature, None, b"second").unwrap();
        assert_eq!(saved_acl(&signature)?, inherited);
        navak_win::file_access::restrict_to_current_user(&signature).unwrap();
        let protected = saved_acl(&signature)?;
        assert_ne!(protected, inherited);
        publish(&Input::open(&input).unwrap(), &signature, None, b"third").unwrap();
        assert_eq!(saved_acl(&signature)?, protected);
        assert_eq!(std::fs::read(signature).unwrap(), b"third");
        Ok(())
    }

    #[test]
    fn existing_signature_with_named_stream_keeps_both_streams() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("manifest");
        let signature = dir.path().join("manifest.minisig");
        let mut stream = signature.as_os_str().to_owned();
        stream.push(":fixture");
        std::fs::write(&input, b"manifest").unwrap();
        std::fs::write(&signature, b"previous").unwrap();
        std::fs::write(&stream, b"annotation").unwrap();
        let err = publish(&Input::open(&input).unwrap(), &signature, None, b"new").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
        assert!(err.to_string().contains("data streams"));
        assert_eq!(std::fs::read(&signature).unwrap(), b"previous");
        assert_eq!(std::fs::read(stream).unwrap(), b"annotation");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn empty_detached_signature_can_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("manifest");
        let output = dir.path().join("manifest.minisig");
        std::fs::write(&input, b"input").unwrap();
        std::fs::write(&output, b"").unwrap();
        publish(&Input::open(&input).unwrap(), &output, None, b"signature").unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"signature");
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt as _;

    fn entries(path: &Path) -> std::io::Result<Vec<String>> {
        let output = navak_win::spawn::command("/bin/ls")
            .arg("-lde")
            .arg(path)
            .output()?;
        if !output.status.success() {
            return Err(std::io::Error::other(format!(
                "ls exited with {}",
                output.status
            )));
        }
        let text = String::from_utf8(output.stdout)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        Ok(text.lines().skip(1).map(str::to_owned).collect())
    }

    #[test]
    fn rotation_preserves_macos_access_and_content() -> std::io::Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("manifest");
        let output = dir.path().join("manifest.minisig");
        std::fs::write(&input, b"manifest").unwrap();
        publish(&Input::open(&input).unwrap(), &output, None, b"before").unwrap();
        let status = navak_win::spawn::command("/bin/chmod")
            .args(["+a", "everyone allow readattr,readextattr"])
            .arg(&output)
            .status()
            .unwrap();
        assert!(status.success());
        let ace = entries(&output)?;
        assert!(!ace.is_empty());
        let before = output.metadata().unwrap();
        publish(&Input::open(&input).unwrap(), &output, None, b"after").unwrap();
        let after = output.metadata().unwrap();
        assert_eq!(entries(&output)?, ace);
        assert_eq!(
            (after.uid(), after.gid(), after.mode()),
            (before.uid(), before.gid(), before.mode())
        );
        assert_eq!(std::fs::read(output).unwrap(), b"after");
        Ok(())
    }
}
