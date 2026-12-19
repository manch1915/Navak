//! Engine-owned temporary profiles. The persistent library key binds each run marker
//! to this library. The open marker also acts as a cross-process lease.
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{Duration, Instant};

use uuid::Uuid;

const BASE: &str = "renderer-temp-v1";
const KEY: &str = "library.key";
const MARKER: &str = ".navak-render-owner";
const OPEN_NO_FOLLOW: u32 = 0x0020_0000 | 0x0200_0000;

fn invalid() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "unexpected diagram profile entry")
}

fn hex_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn open_dir(path: &Path, share: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(0x80)
        .share_mode(share)
        .custom_flags(OPEN_NO_FOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
        return Err(invalid());
    }
    Ok(file)
}

struct Base {
    dir: PathBuf,
    _pins: Vec<File>,
    _key_file: File,
    key: String,
}

impl Base {
    fn open(root: &Path, create: bool) -> io::Result<Self> {
        let Some(Component::Prefix(p)) = root.components().next() else {
            return Err(invalid());
        };
        let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = p.kind() else {
            return Err(invalid());
        };
        if !root.is_absolute()
            || !navak_win::file_links::is_local_ntfs(drive).map_err(io::Error::other)?
        {
            return Err(invalid());
        }
        let dir = root.join(BASE);
        let mut path = PathBuf::new();
        let mut pins = Vec::new();
        for part in dir.components() {
            if matches!(part, Component::ParentDir) {
                return Err(invalid());
            }
            path.push(part);
            if !matches!(part, Component::Normal(_)) {
                continue;
            }
            if create && path == dir {
                match fs::create_dir(&dir) {
                    Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
                    _ => {}
                }
            }
            let guard = open_dir(&path, 1)?;
            if let Some(parent_guard) = pins.last_mut() {
                // The pinned child keeps its parent nonempty. Allow writes to unrelated
                // siblings while still denying rename/delete of this ancestor.
                *parent_guard = open_dir(path.parent().ok_or_else(invalid)?, 3)?;
            }
            pins.push(guard);
        }
        let key_path = dir.join(KEY);
        if create && fs::symlink_metadata(&key_path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
        {
            // Publish a complete key. An interrupted first open leaves no partial key.
            let stage = dir.join(format!(".init-{}", Uuid::new_v4().simple()));
            let file = navak_win::file_rename::StagedFile::create(&stage)?;
            write!(file.file(), "{}", Uuid::new_v4().simple())?;
            file.file().sync_all()?;
            let publication = file.rename_in_parent(KEY, false);
            drop(file);
            if let Err(error) = publication {
                let _ = fs::remove_file(stage);
                if error.kind() != ErrorKind::AlreadyExists {
                    return Err(error);
                }
            }
        }
        let mut key = String::new();
        let mut key_file = open_marker(&key_path, 1)?;
        (&mut key_file).take(33).read_to_string(&mut key)?;
        if !hex_id(&key) {
            return Err(invalid());
        }
        Ok(Self {
            dir,
            _pins: pins,
            _key_file: key_file,
            key,
        })
    }

    fn recover(&self) -> io::Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_prefix("run-"))
                .filter(|s| hex_id(s))
            else {
                continue;
            };
            // Never traverse an unrecognized directory or a junction, even if its name fits.
            let dir = match open_dir(&entry.path(), 1) {
                Ok(dir) => dir,
                Err(e) if transient(&e) || e.kind() == ErrorKind::InvalidData => continue,
                Err(e) => return Err(e),
            };
            let marker_path = entry.path().join(MARKER);
            let mut marker = match open_marker(&marker_path, 0) {
                Ok(marker) => marker,
                Err(e) if transient(&e) || e.kind() == ErrorKind::InvalidData => continue,
                Err(e) => return Err(e),
            };
            let proof = self.proof(id);
            let mut bytes = Vec::new();
            (&mut marker)
                .take((proof.len() + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes == proof.as_bytes() {
                Run {
                    path: entry.path(),
                    dir,
                    marker,
                }
                .clean()?;
            }
        }
        Ok(())
    }

    fn proof(&self, id: &str) -> String {
        format!("navak-diagram-v1\n{}\n{id}\n", self.key)
    }
}

fn open_marker(path: &Path, share: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(share)
        .custom_flags(OPEN_NO_FOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.file_attributes() & 0x400 != 0
        || navak_win::file_links::link_count(&file).map_err(io::Error::other)? != 1
    {
        return Err(invalid());
    }
    Ok(file)
}

fn transient(error: &io::Error) -> bool {
    error.kind() == ErrorKind::NotFound || matches!(error.raw_os_error(), Some(32 | 33))
}

struct Run {
    path: PathBuf,
    dir: File,
    marker: File,
}

impl Run {
    fn clean(self) -> io::Result<()> {
        // Keep the directory and verified lease pinned through the recursive operations.
        // Windows remove_dir_all opens entries without following reparse points and is
        // race-resistant. The final removal of the run itself is strictly nonrecursive.
        let end = Instant::now() + Duration::from_secs(4);
        loop {
            match self.clean_contents() {
                Ok(()) => break,
                Err(e)
                    if Instant::now() < end
                        && (transient(&e) || e.kind() == ErrorKind::PermissionDenied) =>
                {
                    std::thread::sleep(Duration::from_millis(100))
                }
                Err(e) => return Err(e),
            }
        }
        drop(self.marker);
        fs::remove_file(self.path.join(MARKER))?;
        drop(self.dir);
        fs::remove_dir(&self.path)
    }

    fn clean_contents(&self) -> io::Result<()> {
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            if entry.file_name() == MARKER {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_attributes() & 0x10 == 0 {
                fs::remove_file(path)?;
            } else if meta.file_attributes() & 0x400 != 0 {
                fs::remove_dir(path)?;
            } else {
                fs::remove_dir_all(path)?;
            }
        }
        Ok(())
    }
}

pub(super) struct Profile {
    run: Run,
    _base: Base,
}

impl Profile {
    pub(super) fn new(root: &Path) -> io::Result<Self> {
        let base = Base::open(root, true)?;
        base.recover()?;
        let id = Uuid::new_v4().simple().to_string();
        let path = base.dir.join(format!("run-{id}"));
        fs::create_dir(&path)?;
        let dir = open_dir(&path, 1)?;
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(OPEN_NO_FOLLOW)
            .open(path.join(MARKER))?;
        marker.write_all(base.proof(&id).as_bytes())?;
        marker.sync_all()?;
        Ok(Self {
            run: Run { path, dir, marker },
            _base: base,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.run.path
    }
    pub(super) fn clean(self) -> io::Result<()> {
        self.run.clean()
    }
}

pub(super) fn recover(root: &Path) -> io::Result<()> {
    match Base::open(root, false) {
        Ok(base) => base.recover(),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    const CHILD_ROOT: &str = "NAVAK_TEST_CRASHED_DIAGRAM_PROFILE";

    #[test]
    fn diagram_profile_child_exits_without_destructors() {
        let Some(root) = std::env::var_os(CHILD_ROOT) else {
            return;
        };
        let profile = Profile::new(Path::new(&root)).unwrap();
        fs::create_dir(profile.path().join("profile")).unwrap();
        fs::write(
            profile.path().join("profile/test-cache"),
            b"private fixture",
        )
        .unwrap();
        // Simulate abruptly losing all engine handles, bypassing normal renderer cleanup.
        std::process::exit(71);
    }

    #[test]
    fn reopening_recovers_an_abrupt_exit_and_preserves_other_directories() {
        let root = tempfile::tempdir().unwrap();
        let active = Profile::new(root.path()).unwrap();
        let status = navak_win::spawn::command(std::env::current_exe().unwrap())
            .arg("diagram_profile_child_exits_without_destructors")
            .env(CHILD_ROOT, root.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(71));
        let dir = root.path().join(BASE);
        let crashed = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.join("profile/test-cache").exists())
            .unwrap();
        let foreign = dir.join("run-00000000000000000000000000000001");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join(MARKER), b"not owned").unwrap();
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"foreign fixture").unwrap();
        navak_win::junction::create(&crashed.join("linked"), &outside).unwrap();
        let linked_root = dir.join("run-00000000000000000000000000000002");
        navak_win::junction::create(&linked_root, &outside).unwrap();
        recover(root.path()).unwrap();
        assert!(!crashed.exists());
        assert!(active.path().is_dir());
        assert!(foreign.join(MARKER).is_file());
        assert!(linked_root.exists());
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"foreign fixture");
        active.clean().unwrap();
        navak_win::junction::remove(&linked_root).unwrap();
    }
}
