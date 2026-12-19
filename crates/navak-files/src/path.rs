//! The project root and the relative paths that come from outside the crate.
//!
//! A [`RelPath`] is checked as text before anything touches the disk: no way out of the
//! root (`..`, absolute paths, drive letters, UNC and `\\?\` prefixes, alternate data
//! streams), no Windows device names, no control characters. Then [`pin`] walks it part by
//! part, from the drive down through the root, opening each part without following a link
//! and refusing any part that is a symbolic link or a junction. Every opened part stays
//! open, without letting anyone delete or rename it, until the caller is done: no part of
//! the walked path can be swapped for a link between the check and the use, so a link can
//! never lead the crate outside the root.

use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Component, Path, PathBuf, Prefix};

use crate::Error;

/// `FILE_FLAG_OPEN_REPARSE_POINT`: open a link itself instead of what it points to.
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
/// `FILE_FLAG_BACKUP_SEMANTICS`: needed to open a directory.
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
/// `FILE_SHARE_READ | FILE_SHARE_WRITE`, without `FILE_SHARE_DELETE`: while the handle is
/// open nobody can delete or rename the part.
const SHARE_READ_WRITE: u32 = 0x0000_0001 | 0x0000_0002;

/// Longest relative path accepted, in characters. Well over `MAX_PATH`: long paths work.
pub const MAX_REL_PATH_LEN: usize = 4096;
/// Longest single name, in characters (the NTFS limit).
pub const MAX_NAME_LEN: usize = 255;

/// The directory a project's tree is shown from.
///
/// Made once from an absolute local path; stored in its canonical form, so every path the
/// crate builds below it is a `\\?\` path and long paths work without extra steps.
#[derive(Clone, PartialEq, Eq)]
pub struct Root {
    path: PathBuf,
}

impl Root {
    /// Checks and resolves `path`: absolute, on a local drive (not a network share, also
    /// after resolving a mapped drive letter), an existing directory, and reached without
    /// a symbolic link or a junction on the way.
    pub fn new(path: &Path) -> Result<Self, Error> {
        local_name(path)?;
        // Held open while the canonical form is taken, so it names what was checked.
        let pinned = pin_path(path, &[]).map_err(|err| match err {
            Error::Link => Error::InvalidRoot("reached through a link"),
            Error::NotADirectory => Error::InvalidRoot("not a directory"),
            other => other,
        })?;
        if !pinned.meta.is_dir() {
            return Err(Error::InvalidRoot("not a directory"));
        }
        let canonical = fs::canonicalize(path).map_err(|e| Error::io("root", e))?;
        drop(pinned);
        if !is_local_canonical(&canonical) {
            return Err(Error::InvalidRoot("not on a local drive"));
        }
        Ok(Self { path: canonical })
    }

    /// The canonical path of the root.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Opens a plain local project file on its checked handle. In particular, a
    /// launch configuration must never follow a junction or hydrate a cloud placeholder.
    ///
    /// # Errors
    /// Returns a path or I/O error for a missing, linked, or unreadable file.
    pub fn open_local_file(&self, path: &RelPath) -> Result<File, Error> {
        use std::os::windows::fs::MetadataExt as _;
        let pinned = pin(self, path)?;
        if !pinned.meta.is_file() {
            return Err(Error::NotAFile);
        }
        for part in &pinned.handles {
            let attrs = part
                .metadata()
                .map_err(|err| Error::io("open", err))?
                .file_attributes();
            if attrs & 0x0400 != 0 {
                // FILE_ATTRIBUTE_REPARSE_POINT
                return Err(Error::Link);
            }
        }
        pinned.into_last().ok_or(Error::NotAFile)
    }

    /// Walks the root again, from the drive down, without following a link, and holds every
    /// part open so that none can be deleted, renamed or replaced until the [`HeldRoot`] is
    /// dropped: for handing the root to something that opens it by path, such as the working
    /// directory of a new process.
    ///
    /// # Errors
    ///
    /// [`Error::Link`] when a part has become a link since the root was made,
    /// [`Error::NotADirectory`] when the root is no longer a directory, [`Error::NotFound`]
    /// when it is gone.
    pub fn hold(&self) -> Result<HeldRoot, Error> {
        let pinned = pin(self, &RelPath::root())?;
        if !pinned.meta.is_dir() {
            return Err(Error::NotADirectory);
        }
        Ok(HeldRoot { pinned })
    }
}

fn local_name(path: &Path) -> Result<(), Error> {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
            _ => return Err(Error::InvalidRoot("not on a local drive")),
        },
        _ => return Err(Error::InvalidRoot("not an absolute path")),
    }
    if !path.is_absolute() {
        return Err(Error::InvalidRoot("not an absolute path"));
    }
    Ok(())
}

/// A local file and its ancestors kept open without delete sharing.
pub struct PinnedLocalFile {
    file: File,
    parents: Vec<File>,
}

impl PinnedLocalFile {
    /// Stable volume and file identity from the checked leaf handle.
    pub fn identity(&self) -> Result<[u8; 24], Error> {
        navak_win::file_rename::file_identity(&self.file).map_err(|e| Error::io("file identity", e))
    }

    /// The same open handle whose path was checked.
    pub fn file(&mut self) -> &mut File {
        &mut self.file
    }

    /// Reject any part that gained a reparse attribute since the walk.
    pub fn check_plain(&self) -> Result<(), Error> {
        for part in self.parents.iter().chain(std::iter::once(&self.file)) {
            check_plain_part(&part.metadata().map_err(|err| Error::io("open", err))?)?;
        }
        Ok(())
    }
}

fn check_plain_part(meta: &Metadata) -> Result<(), Error> {
    use std::os::windows::fs::MetadataExt as _;
    if meta.file_attributes() & 0x0400 != 0 {
        return Err(Error::Link);
    }
    Ok(())
}

impl Root {
    /// Walk the original local spelling under a pinned, reparse-free root.
    /// Keep even the leaf's parent directories until the reader is finished.
    pub fn pin_local_file(root: &Path, path: &RelPath) -> Result<PinnedLocalFile, Error> {
        let mut pinned = strict_local(root, &path.parts)?;
        if !pinned.meta.is_file() {
            return Err(Error::NotAFile);
        }
        let file = pinned.handles.pop().ok_or(Error::NotAFile)?;
        Ok(PinnedLocalFile {
            file,
            parents: pinned.handles,
        })
    }

    /// Pin a local directory before a bounded name enumeration.
    pub fn pin_local_dir(path: &Path) -> Result<HeldRoot, Error> {
        let pinned = strict_local(path, &[])?;
        if !pinned.meta.is_dir() {
            return Err(Error::NotADirectory);
        }
        Ok(HeldRoot { pinned })
    }
}

fn strict_local(root: &Path, parts: &[String]) -> Result<Pinned, Error> {
    local_name(root)?;
    for component in root.components() {
        if let Component::Normal(part) = component {
            check_part(
                part.to_str()
                    .ok_or(Error::InvalidRoot("non-Unicode name"))?,
            )?;
        }
    }
    let pinned = walk(root, parts, true)?;
    if !is_local_canonical(&fs::canonicalize(root).map_err(|err| Error::io("root", err))?) {
        return Err(Error::InvalidRoot("not on a local drive"));
    }
    Ok(pinned)
}

/// A [`Root`] whose every part is held open; see [`Root::hold`].
#[derive(Debug)]
pub struct HeldRoot {
    pinned: Pinned,
}

impl HeldRoot {
    /// Stable volume and directory identity from the checked leaf handle.
    pub fn identity(&self) -> Result<[u8; 24], Error> {
        let leaf = self.pinned.handles.last().ok_or(Error::NotADirectory)?;
        navak_win::file_rename::file_identity(leaf).map_err(|e| Error::io("directory identity", e))
    }

    /// The held folder spelled for a program that cannot take a `\\?\` path (the working
    /// folder of a new process): `C:\…`, with the same names as the held path. Only when
    /// that spelling names the same folder: a name that ordinary path rules would rewrite
    /// (a trailing dot or space, a device name, a character those rules treat as special)
    /// is refused rather than shortened into another folder's name.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRoot`] when the plain spelling would name another path.
    pub fn launch_path(&self) -> Result<PathBuf, Error> {
        let rewritten = || Error::InvalidRoot("its name changes without the \\\\?\\ prefix");
        let mut plain = PathBuf::new();
        for component in self.pinned.path.components() {
            match component {
                Component::Prefix(prefix) => match prefix.kind() {
                    Prefix::VerbatimDisk(letter) | Prefix::Disk(letter) => {
                        plain.push(format!("{}:\\", char::from(letter)));
                    }
                    _ => return Err(Error::InvalidRoot("not on a local drive")),
                },
                Component::RootDir => {}
                Component::Normal(name) => {
                    let name = name.to_str().ok_or_else(rewritten)?;
                    check_part(name).map_err(|_| rewritten())?;
                    plain.push(name);
                }
                Component::CurDir | Component::ParentDir => return Err(rewritten()),
            }
        }
        Ok(plain)
    }

    /// Checks every held part again on its own handle: none has become a symbolic link or a
    /// junction in place since the hold (a directory keeps its handle while it gains a mount
    /// point), and the folder is still a folder.
    ///
    /// # Errors
    ///
    /// [`Error::Link`] when a part has become a link, [`Error::NotADirectory`] when the
    /// folder no longer is one.
    pub fn check_unchanged(&self) -> Result<(), Error> {
        for handle in &self.pinned.handles {
            let meta = handle.metadata().map_err(|e| Error::io("resolve", e))?;
            if meta.file_type().is_symlink() {
                return Err(Error::Link);
            }
            if !meta.is_dir() {
                return Err(Error::NotADirectory);
            }
        }
        Ok(())
    }
}

impl fmt::Debug for Root {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Root({})", self.path.display())
    }
}

/// A path below a [`Root`], checked to stay inside it. The empty path is the root itself.
///
/// Parts are separated by `/` or `\`. Each part is a plain name: not empty, not `.` or `..`,
/// no `< > : " | ? *` and no control characters (so no drive letter, stream name or line
/// break), no trailing dot or space, and not a Windows device name such as `CON`, `NUL` or
/// `COM1` (with or without an extension).
#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath {
    parts: Vec<String>,
}

impl RelPath {
    /// The root itself.
    pub fn root() -> Self {
        Self::default()
    }

    /// Parses and checks `text`. The empty string is the root.
    pub fn parse(text: &str) -> Result<Self, Error> {
        if text.is_empty() {
            return Ok(Self::root());
        }
        if text.chars().count() > MAX_REL_PATH_LEN {
            return Err(Error::InvalidPath("too long"));
        }
        let mut parts = Vec::new();
        for part in text.split(['/', '\\']) {
            check_part(part)?;
            parts.push(part.to_owned());
        }
        Ok(Self { parts })
    }

    /// This path with one more name, which is checked the same way.
    pub fn join(&self, name: &str) -> Result<Self, Error> {
        check_part(name)?;
        let mut parts = self.parts.clone();
        parts.push(name.to_owned());
        Ok(Self { parts })
    }

    /// Whether this is the root.
    pub fn is_root(&self) -> bool {
        self.parts.is_empty()
    }

    /// The names from the root down.
    pub fn parts(&self) -> &[String] {
        &self.parts
    }

    /// The path with `/` separators; empty for the root.
    pub fn as_slash(&self) -> String {
        self.parts.join("/")
    }

    /// The path below `root`, without touching the disk.
    pub(crate) fn under(&self, root: &Root) -> PathBuf {
        let mut path = root.path.clone();
        for part in &self.parts {
            path.push(part);
        }
        path
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_slash())
    }
}

impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RelPath({})", self.as_slash())
    }
}

fn check_part(part: &str) -> Result<(), Error> {
    if part.is_empty() {
        return Err(Error::InvalidPath(
            "empty part, absolute path or doubled separator",
        ));
    }
    if part == "." || part == ".." {
        return Err(Error::InvalidPath("'.' or '..' part"));
    }
    if part.chars().count() > MAX_NAME_LEN {
        return Err(Error::InvalidPath("name too long"));
    }
    if part.chars().any(|c| {
        c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\')
    }) {
        return Err(Error::InvalidPath("has a forbidden character"));
    }
    if part.ends_with('.') || part.ends_with(' ') {
        return Err(Error::InvalidPath("ends with a dot or a space"));
    }
    if is_device_name(part) {
        return Err(Error::InvalidPath("is a Windows device name"));
    }
    Ok(())
}

/// Whether `part` names a DOS device, which Windows opens instead of a file whatever the
/// directory and extension (`nul.txt` is `NUL`).
pub(crate) fn is_device_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix) {
            let mut chars = rest.chars();
            if let (Some(c), None) = (chars.next(), chars.next())
                && matches!(c, '0'..='9' | '¹' | '²' | '³')
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
thread_local! {
    /// Run by [`between_steps`] on this thread: lets a test change the tree between the
    /// check of a path and its use.
    pub(crate) static BETWEEN_STEPS: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        std::cell::RefCell::new(None);
}

/// The moment between checking a path and using it; tests hook in here.
#[cfg(test)]
pub(crate) fn between_steps() {
    BETWEEN_STEPS.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

#[cfg(not(test))]
#[inline]
pub(crate) fn between_steps() {}

/// Whether a canonical path (as `fs::canonicalize` gives it) is on a local drive:
/// `\\?\C:\…`, not `\\?\UNC\…` or a device.
pub(crate) fn is_local_canonical(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_))
    )
}

/// A path that [`pin`] walked: every part exists, none is a link, and every part is held
/// open so that none can be deleted, renamed or replaced until this is dropped.
#[derive(Debug)]
pub(crate) struct Pinned {
    /// The full path.
    pub(crate) path: PathBuf,
    /// Metadata of the last part, from its handle, not following links.
    pub(crate) meta: Metadata,
    /// The open parts, the last one last.
    handles: Vec<File>,
}

impl Pinned {
    /// The handle of the last part, opened for reading without following a link.
    pub(crate) fn into_last(mut self) -> Option<File> {
        self.handles.pop()
    }
}

/// Walks `rel` from `root` one part at a time, from the drive down: each part must exist,
/// every part but the last must be a directory, and no part may be a symbolic link or a
/// junction. Each part is checked on its own open handle, and the handles stay open (see
/// [`Pinned`]), so the path cannot change between this check and its use.
pub(crate) fn pin(root: &Root, rel: &RelPath) -> Result<Pinned, Error> {
    pin_path(&root.path, &rel.parts)
}

/// [`pin`] for an absolute local path followed by plain names.
fn pin_path(base: &Path, parts: &[String]) -> Result<Pinned, Error> {
    walk(base, parts, false)
}

fn walk(base: &Path, parts: &[String], plain: bool) -> Result<Pinned, Error> {
    let mut path = PathBuf::new();
    let mut names: Vec<&std::ffi::OsStr> = Vec::new();
    for component in base.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => path.push(component),
            Component::CurDir => {}
            Component::ParentDir => return Err(Error::InvalidRoot("not a plain absolute path")),
            Component::Normal(name) => names.push(name),
        }
    }
    names.extend(parts.iter().map(|p| std::ffi::OsStr::new(p.as_str())));
    // The drive itself cannot be renamed; it is opened only when it is the whole path.
    let mut handles = Vec::with_capacity(names.len());
    let mut meta = None;
    if names.is_empty() {
        let handle = open_part(&path)?;
        let part_meta = handle.metadata().map_err(|e| Error::io("resolve", e))?;
        if plain {
            check_plain_part(&part_meta)?;
        }
        meta = Some(part_meta);
        handles.push(handle);
    }
    for (index, name) in names.iter().enumerate() {
        path.push(name);
        let handle = open_part(&path)?;
        let part_meta = handle.metadata().map_err(|e| Error::io("resolve", e))?;
        if plain {
            check_plain_part(&part_meta)?;
        }
        if part_meta.file_type().is_symlink() {
            return Err(Error::Link);
        }
        if index + 1 < names.len() && !part_meta.is_dir() {
            return Err(Error::NotADirectory);
        }
        handles.push(handle);
        meta = Some(part_meta);
    }
    let meta = meta.ok_or(Error::InvalidRoot("not an absolute path"))?;
    Ok(Pinned {
        path,
        meta,
        handles,
    })
}

/// Opens one part of a path for reading, without following a link at it, and without
/// letting anyone delete or rename it while the handle is open.
fn open_part(path: &Path) -> Result<File, Error> {
    OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|e| Error::io("resolve", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_relative_paths_should_parse() {
        assert!(RelPath::parse("").is_ok_and(|p| p.is_root()));
        let p = RelPath::parse(r"src\main.rs").ok();
        assert_eq!(p.map(|p| p.as_slash()).as_deref(), Some("src/main.rs"));
        assert!(RelPath::parse(".gitignore").is_ok());
        assert!(RelPath::parse(".git/HEAD").is_ok());
        assert!(RelPath::parse("папка/файл.txt").is_ok());
    }

    #[test]
    fn paths_that_leave_the_root_or_name_a_device_should_be_refused() {
        for bad in [
            "..",
            "../x",
            "a/../../x",
            "/abs",
            r"\abs",
            r"C:\x",
            "C:x",
            r"\\server\share",
            r"\\?\C:\x",
            r"\\.\PhysicalDrive0",
            "a//b",
            "a/",
            "./a",
            "file.txt:stream",
            "file.txt::$DATA",
            "NUL",
            "nul.txt",
            "a/CON",
            "com1.log",
            "LPT9",
            "a\nb",
            "trailing.",
            "trailing ",
            "a*b",
        ] {
            assert!(RelPath::parse(bad).is_err(), "{bad:?}");
        }
        assert!(RelPath::parse(&"a/".repeat(3000)).is_err());
        assert!(RelPath::parse(&"a".repeat(256)).is_err());
    }

    #[test]
    fn join_should_check_the_new_name() {
        let root = RelPath::root();
        assert!(root.join("src").is_ok());
        assert!(root.join("..").is_err());
        assert!(root.join("a/b").is_err());
    }

    #[test]
    fn a_held_root_should_be_spelled_plainly_only_as_itself() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let plain = dir.path().join("папка");
        fs::create_dir(&plain).unwrap_or_else(|e| panic!("{e}"));
        let dotted = PathBuf::from(format!(r"\\?\{}\name.", dir.path().display()));
        fs::create_dir(&dotted).unwrap_or_else(|e| panic!("{e}"));

        let held = Root::new(&plain).and_then(|root| root.hold());
        let spelled = held.as_ref().ok().and_then(|held| held.launch_path().ok());
        let dotted_held = Root::new(&dotted).and_then(|root| root.hold());
        let dotted_spelled = dotted_held
            .as_ref()
            .ok()
            .map(|held| held.launch_path().is_ok());
        drop((held, dotted_held));
        let _ = fs::remove_dir(&dotted);

        let expected = fs::canonicalize(&plain).ok().map(|p| {
            PathBuf::from(
                p.display()
                    .to_string()
                    .trim_start_matches(r"\\?\")
                    .to_owned(),
            )
        });
        assert_eq!(spelled, expected);
        assert_eq!(dotted_spelled, Some(false));
    }

    #[test]
    fn a_held_root_that_gains_a_mount_point_in_place_should_be_reported() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = dir.path().join("root");
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir(&root).unwrap_or_else(|e| panic!("{e}"));
        fs::create_dir(&elsewhere).unwrap_or_else(|e| panic!("{e}"));
        let held = Root::new(&root)
            .and_then(|r| r.hold())
            .unwrap_or_else(|e| panic!("{e}"));

        let before = held.check_unchanged();
        let mounted = navak_win::junction::mount_existing(&root, &elsewhere);
        let after = held.check_unchanged();
        drop(held);
        let _ = navak_win::junction::remove(&root);

        assert!(before.is_ok());
        assert!(mounted.is_ok(), "{mounted:?}");
        assert!(matches!(after, Err(Error::Link)), "{after:?}");
    }

    #[test]
    fn transcript_handle_refuses_a_junction_in_the_configured_root_or_its_children() {
        let area = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let target = area.path().join("target");
        let link = area.path().join("link");
        fs::create_dir(&target).unwrap_or_else(|e| panic!("{e}"));
        fs::write(target.join("day.jsonl"), b"fixture").unwrap_or_else(|e| panic!("{e}"));
        navak_win::junction::create(&link, &target).unwrap_or_else(|e| panic!("{e}"));
        let leaf = RelPath::parse("day.jsonl").unwrap_or_else(|e| panic!("{e}"));
        let under = RelPath::parse("link/day.jsonl").unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            Root::pin_local_file(&link, &leaf),
            Err(Error::Link)
        ));
        assert!(matches!(
            Root::pin_local_file(area.path(), &under),
            Err(Error::Link)
        ));
        navak_win::junction::remove(&link).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn a_root_should_be_a_local_absolute_directory() {
        assert!(Root::new(Path::new("relative")).is_err());
        assert!(Root::new(Path::new(r"\\server\share\x")).is_err());
        assert!(Root::new(Path::new(r"\x")).is_err());
    }
}
