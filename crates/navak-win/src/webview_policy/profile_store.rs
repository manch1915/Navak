//! Shared by the installed helper and the engine, which have separate Cargo workspaces.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_ID_INFO, FILE_SHARE_READ, FileIdInfo, GetFileInformationByHandleEx,
};

#[derive(Debug)]
pub(super) enum Error {
    Profile,
    DebugPort,
    Io(io::Error),
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

#[derive(Debug)]
pub(super) struct Directory {
    pub(super) path: PathBuf,
    _data: File,
    _namespace: File,
}

impl Directory {
    /// The engine prepares the namespace. The helper must receive its exact absolute name.
    pub(super) fn open(
        data: &Path,
        install: &Path,
        supplied: Option<&Path>,
    ) -> Result<Self, Error> {
        let root = pin_directory(data)?;
        // M7 has not shipped. Start fresh for each portable installation, leaving the old
        // unscoped prototype UDF untouched. One direct child also avoids intermediate aliases.
        let path = data.canonicalize()?.join(install_namespace(install)?);
        if let Some(supplied) = supplied {
            if supplied.as_os_str() != path.as_os_str() {
                return Err(Error::Profile);
            }
        } else {
            match fs::create_dir(&path) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
        }
        let namespace = pin_directory(&path)?;
        let dir = Self {
            path,
            _data: root,
            _namespace: namespace,
        };
        dir.check()?;
        Ok(dir)
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        check_children(&self.path)?;
        let chromium = self.path.join("EBWebView");
        match pin_directory(&chromium) {
            Ok(_pin) => check_children(&chromium),
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn install_namespace(install: &Path) -> Result<String, Error> {
    let canonical = install.canonicalize()?;
    let directory = pin_directory(&canonical)?;
    let mut id = FILE_ID_INFO::default();
    // SAFETY: the handle names the open installation directory, and the output buffer
    // has the exact type and size that FileIdInfo requires.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(directory.as_raw_handle()),
            FileIdInfo,
            (&raw mut id).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .map_err(io::Error::from)?;
    if id.VolumeSerialNumber == 0 || id.FileId.Identifier == [0; 16] {
        return Err(Error::Profile);
    }
    let mut hash = Sha256::new();
    hash.update(id.VolumeSerialNumber.to_le_bytes());
    hash.update(id.FileId.Identifier);
    for unit in canonical.as_os_str().encode_wide() {
        hash.update(unit.to_le_bytes());
    }
    Ok(format!("browser-{:x}", hash.finalize()))
}

fn pin_directory(path: &Path) -> Result<File, Error> {
    // Open the entry itself. Denying write/delete sharing prevents retagging or replacing
    // the directory while held; Chromium can still create and update its files below it.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(Error::Profile);
    }
    Ok(file)
}

fn check_children(dir: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(dir.join("DevToolsActivePort")) {
        Ok(_) => return Err(Error::DebugPort),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // Chromium chooses the on-disk names of named profiles. Inspect only immediate entries
    // in this installation's own UDF, using directory-entry metadata without following links.
    for child in fs::read_dir(dir)? {
        if child?.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(Error::Profile);
        }
    }
    Ok(())
}
