//! Pictures of messages to Codex, as files Codex reads (`localImage`).
//!
//! Codex takes a picture only by path. The engine copies the attachment's
//! file into a folder of its own data directory, under a random name that
//! carries nothing of the message or of the name the client gave. A copy
//! lives as long as the turn that took it in: it is deleted when that turn
//! ends, when the message was not taken in after all, when the process is
//! gone, and, for copies an engine that stopped abruptly left behind, when
//! the manager starts. The folder is never the user's project and never
//! Codex's own home.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::attachments::{is_plain_dir, is_plain_file};

/// Bytes read to tell a picture by its signature.
const SIGNATURE_BYTES: usize = 16;

/// The copies of one process, each under the tag of the message it belongs
/// to. Dropping it deletes what is left.
#[derive(Debug)]
pub(crate) struct InputFiles {
    dir: Option<PathBuf>,
    files: Mutex<Vec<(String, PathBuf)>>,
}

impl InputFiles {
    /// Copies go to `dir`; without one, pictures cannot be sent.
    pub(crate) fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            files: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(String, PathBuf)>> {
        // Plain pushes and drains: a panic cannot leave the list half-written.
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Remembers a copy made for the message tagged `tag`.
    pub(crate) fn add(&self, tag: &str, path: PathBuf) {
        self.lock().push((tag.to_owned(), path));
    }

    /// Deletes the copies of the message tagged `tag`: it was not taken in.
    pub(crate) fn remove_tag(&self, tag: &str) {
        let gone: Vec<(String, PathBuf)> = {
            let mut files = self.lock();
            let (gone, kept) = std::mem::take(&mut *files)
                .into_iter()
                .partition(|(owner, _)| owner == tag);
            *files = kept;
            gone
        };
        self.keep_left(remove(gone));
    }

    /// Deletes every copy: the turn that used them ended, or the process.
    pub(crate) fn remove_all(&self) {
        let gone: Vec<(String, PathBuf)> = self.lock().drain(..).collect();
        self.keep_left(remove(gone));
    }

    /// Copies that could not be deleted stay owned: the next removal (the
    /// turn's end, the process's) tries them again.
    fn keep_left(&self, left: Vec<(String, PathBuf)>) {
        if !left.is_empty() {
            self.lock().extend(left);
        }
    }
}

impl Drop for InputFiles {
    fn drop(&mut self) {
        self.remove_all();
    }
}

/// Deletes `files`; returns those still on disk.
fn remove(files: Vec<(String, PathBuf)>) -> Vec<(String, PathBuf)> {
    let mut left = Vec::new();
    for (tag, path) in files {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            // Only the kind: the path names the engine's data folder.
            Err(err) => {
                tracing::warn!(kind = ?err.kind(), "a picture copy for Codex was not deleted");
                left.push((tag, path));
            }
        }
    }
    left
}

/// Whether `name` is one the engine gives its copies: the 32 lowercase hex
/// digits of a random uuid and a picture's extension.
fn is_copy_name(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some((stem, ext)) = name.split_once('.') else {
        return false;
    };
    stem.len() == 32
        && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && matches!(ext, "png" | "jpg" | "gif" | "webp")
}

/// Copies the pictures `(source, bytes)` into the folder of `files`, each
/// owned under `tag` as soon as it exists: a caller that stops waiting
/// (a deadline, a teardown) leaves nothing behind, since the copies are
/// deleted with `files`, which the copying keeps alive until it ends. On a
/// failure the copies of `tag` are deleted at once.
///
/// # Errors
/// No folder is set up, or [`copy_picture`] failed for one of them.
pub(crate) async fn copy_pictures(
    files: Arc<InputFiles>,
    pictures: Vec<(PathBuf, u64)>,
    tag: String,
) -> io::Result<Vec<PathBuf>> {
    copy_pictures_after(files, pictures, tag, || ()).await
}

/// [`copy_pictures`], running `first` on the copying thread before it
/// starts; what `first` returns is dropped once the copying let go of
/// `files`.
async fn copy_pictures_after<G>(
    files: Arc<InputFiles>,
    pictures: Vec<(PathBuf, u64)>,
    tag: String,
    first: impl FnOnce() -> G + Send + 'static,
) -> io::Result<Vec<PathBuf>> {
    let Some(dir) = files.dir().map(PathBuf::from) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no folder for pictures is set up",
        ));
    };
    tokio::task::spawn_blocking(move || {
        let running = first();
        let mut copies = Vec::with_capacity(pictures.len());
        let mut failed = None;
        for (source, bytes) in &pictures {
            match copy_picture(&dir, source, *bytes) {
                Ok(copy) => {
                    files.add(&tag, copy.clone());
                    copies.push(copy);
                }
                Err(err) => {
                    files.remove_tag(&tag);
                    failed = Some(err);
                    break;
                }
            }
        }
        drop(files);
        drop(running);
        match failed {
            Some(err) => Err(err),
            None => Ok(copies),
        }
    })
    .await
    .map_err(|_| io::Error::other("copying the pictures did not finish"))?
}

/// The extension Codex should see for a picture of this signature.
fn extension(head: &[u8]) -> Option<&'static str> {
    Some(match navak_agents::image::sniff(head)? {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => return None,
    })
}

/// Copies the picture at `source`, which must be exactly `bytes` long and
/// start like a picture, into `dir` under a new random name. Blocking.
///
/// # Errors
/// The folder is not a plain directory, the source is not a plain file of
/// that size, it is not a picture, or the disk failed; nothing is left in
/// `dir` then.
pub(crate) fn copy_picture(dir: &Path, source: &Path, bytes: u64) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    if !is_plain_dir(dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the folder for pictures is not a plain directory",
        ));
    }
    if !is_plain_file(source) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the picture is not a plain file",
        ));
    }
    let mut input = fs::File::open(source)?;
    if input.metadata()?.len() != bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the picture changed since it was checked",
        ));
    }
    let mut head = [0u8; SIGNATURE_BYTES];
    let mut filled = 0;
    while filled < head.len() {
        let read = input.read(&mut head[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    let ext = extension(&head[..filled])
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the file is not a picture"))?;
    let target = dir.join(format!("{}.{ext}", uuid::Uuid::new_v4().simple()));
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)?;
    let written = (|| {
        output.write_all(&head[..filled])?;
        let rest = bytes.saturating_sub(filled as u64);
        // One byte more than expected tells a file that grew meanwhile.
        let copied = io::copy(&mut (&mut input).take(rest + 1), &mut output)?;
        if copied != rest {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the picture changed while it was copied",
            ));
        }
        output.flush()
    })();
    drop(output);
    if let Err(err) = written {
        let _ = fs::remove_file(&target);
        return Err(err);
    }
    Ok(target)
}

/// Deletes the copies a previous engine left directly in `dir`: plain files
/// named the way the engine names its copies. Anything else, links
/// included, is left alone, and so is a `dir` that is a link. Blocking.
///
/// # Errors
/// The folder could not be read.
pub(crate) fn clear(dir: &Path) -> io::Result<usize> {
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    }
    if !is_plain_dir(dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the folder for pictures is not a plain directory",
        ));
    }
    let mut removed = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !is_copy_name(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        if is_plain_file(&path) && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x03\0\0\0\x02";

    #[test]
    fn a_copy_should_keep_the_bytes_under_a_random_name() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("secret plan.png");
        fs::write(&source, PNG).unwrap();
        let inputs = dir.path().join("inputs");

        let copy = copy_picture(&inputs, &source, PNG.len() as u64).unwrap();

        assert_eq!(fs::read(&copy).unwrap(), PNG);
        assert_eq!(copy.parent(), Some(inputs.as_path()));
        let name = copy.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(".png") && !name.contains("secret"), "{name}");
    }

    #[test]
    fn a_file_that_is_no_picture_or_changed_should_not_be_copied() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("a.png");
        fs::write(&text, b"just some words, not a picture").unwrap();
        let png = dir.path().join("b.png");
        fs::write(&png, PNG).unwrap();
        let inputs = dir.path().join("inputs");

        let not_picture = copy_picture(&inputs, &text, 30);
        let grew = copy_picture(&inputs, &png, PNG.len() as u64 - 1);

        assert_eq!(not_picture.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(grew.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_dir(&inputs).unwrap().count(), 0);
    }

    #[test]
    fn copies_should_go_with_their_message_with_the_turn_and_with_the_owner() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("p.png");
        fs::write(&source, PNG).unwrap();
        let inputs = dir.path().join("inputs");
        let files = InputFiles::new(Some(inputs.clone()));
        let copy = |tag: &str| {
            let path = copy_picture(&inputs, &source, PNG.len() as u64).unwrap();
            files.add(tag, path.clone());
            path
        };
        let (a, b, c) = (copy("a"), copy("b"), copy("b"));

        files.remove_tag("b");
        let after_tag = (a.exists(), b.exists(), c.exists());
        files.remove_all();
        let after_all = a.exists();
        let d = copy("d");
        drop(files);

        assert_eq!(after_tag, (true, false, false));
        assert!(!after_all);
        assert!(!d.exists());
    }

    #[test]
    fn clearing_should_remove_left_copies_only() {
        let dir = tempfile::tempdir().unwrap();
        let inputs = dir.path().join("inputs");
        fs::create_dir_all(inputs.join("nested")).unwrap();
        let left = copy_picture(&inputs, &write_png(dir.path()), PNG.len() as u64).unwrap();
        // Files the engine never names this way: someone else's.
        let others = [
            "left.png",
            "notes.txt",
            "0123456789abcdef.png",
            "0123456789abcdef0123456789abcdef.txt",
            "0123456789abcdef0123456789abcdeg.png",
            "0123456789abcdef0123456789abcdef.png.bak",
        ];
        for name in others {
            fs::write(inputs.join(name), PNG).unwrap();
        }

        let removed = clear(&inputs).unwrap();
        let missing = clear(&dir.path().join("never-made")).unwrap();

        assert_eq!((removed, missing), (1, 0));
        assert!(inputs.join("nested").is_dir());
        assert!(!left.exists());
        for name in others {
            assert!(inputs.join(name).exists(), "{name} was deleted");
        }
    }

    fn write_png(dir: &Path) -> PathBuf {
        let source = dir.join("p.png");
        fs::write(&source, PNG).unwrap();
        source
    }

    fn files_in(dir: &Path) -> usize {
        fs::read_dir(dir).map_or(0, Iterator::count)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn copies_of_a_caller_that_gave_up_should_go_once_the_copying_ends() {
        let dir = tempfile::tempdir().unwrap();
        let source = write_png(dir.path());
        let inputs = dir.path().join("inputs");
        let files = Arc::new(InputFiles::new(Some(inputs.clone())));
        let (go, wait) = std::sync::mpsc::channel::<()>();
        // Disconnected once the copying is over.
        let (running, ended) = std::sync::mpsc::channel::<()>();
        let size = PNG.len() as u64;
        let copying = copy_pictures_after(
            Arc::clone(&files),
            vec![(source.clone(), size), (source, size)],
            "m".to_owned(),
            move || {
                let _ = wait.recv();
                running
            },
        );

        // The caller's deadline passes while the copying waits; then the
        // process (the owner of the copies) goes.
        let gave_up = tokio::time::timeout(Duration::from_millis(50), copying).await;
        drop(files);
        go.send(()).unwrap();
        let over = tokio::task::spawn_blocking(move || ended.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap();

        assert!(gave_up.is_err());
        assert_eq!(over, Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
        assert_eq!(files_in(&inputs), 0, "copies outlived their owner");
    }

    #[tokio::test]
    async fn a_failed_copy_should_take_the_copies_of_its_message_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let source = write_png(dir.path());
        let inputs = dir.path().join("inputs");
        let files = Arc::new(InputFiles::new(Some(inputs.clone())));
        let size = PNG.len() as u64;

        let kept = copy_pictures(Arc::clone(&files), vec![(source.clone(), size)], "a".into())
            .await
            .unwrap();
        let failed = copy_pictures(
            Arc::clone(&files),
            vec![(source.clone(), size), (source, size + 1)],
            "b".into(),
        )
        .await;

        assert!(failed.is_err());
        assert_eq!(files_in(&inputs), 1);
        assert!(kept[0].exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_copy_that_could_not_be_deleted_should_be_tried_again() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let source = write_png(dir.path());
        let inputs = dir.path().join("inputs");
        let files = InputFiles::new(Some(inputs.clone()));
        let a = copy_picture(&inputs, &source, PNG.len() as u64).unwrap();
        let b = copy_picture(&inputs, &source, PNG.len() as u64).unwrap();
        files.add("a", a.clone());
        files.add("b", b.clone());

        // Held open without sharing: the deletes fail once.
        let held_a = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&a)
            .unwrap();
        let held_b = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&b)
            .unwrap();
        files.remove_tag("a");
        files.remove_all();
        let after_failure = (a.exists(), b.exists());
        drop((held_a, held_b));
        files.remove_tag("a");
        let a_after_retry = a.exists();
        drop(files);

        assert_eq!(after_failure, (true, true));
        assert!(!a_after_retry);
        assert!(!b.exists());
    }
}
