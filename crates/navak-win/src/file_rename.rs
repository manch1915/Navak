//! Atomic renaming within an open file's current directory.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::Path;
use std::ptr;

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_RENAME_INFORMATION, FileRenameInformation, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{HANDLE, RtlNtStatusToDosError};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

// FILE_RENAME_INFORMATION has a variable-length UTF-16 tail. NTFS accepts at most 255
// code units in a single component. An inline tail keeps the whole request aligned.
#[repr(C)]
struct Rename {
    flags: u32,
    root: HANDLE,
    length: u32,
    name: [u16; 255],
}
const _: () = assert!(
    std::mem::offset_of!(Rename, name) == std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName)
);

/// Stable volume and file id of an open handle, including across renames. A freshly
/// substituted file with the same initial bytes must not resume another file's cursor.
pub fn file_identity(file: &File) -> io::Result<[u8; 24]> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: the borrowed handle remains open and the supplied output buffer has
    // the size and alignment of the exact requested information class.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call initialized the complete fixed-size structure.
    let info = unsafe { info.assume_init() };
    let mut out = [0; 24];
    out[..8].copy_from_slice(&info.VolumeSerialNumber.to_le_bytes());
    out[8..].copy_from_slice(&info.FileId.Identifier);
    Ok(out)
}

/// Atomically publishes a closed staging file on the same volume with write-through
/// metadata. Source and destination must be siblings; no copy fallback is allowed.
pub fn replace_write_through(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut encoded: Vec<_> = path.as_os_str().encode_wide().collect();
        if !path.is_absolute() || encoded.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        encoded.push(0);
        Ok(encoded)
    }
    let parent = destination
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .canonicalize()?;
    if source
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .canonicalize()?
        != parent
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let from = wide(&parent.join(source.file_name().ok_or(io::ErrorKind::InvalidInput)?))?;
    let to = wide(&parent.join(destination.file_name().ok_or(io::ErrorKind::InvalidInput)?))?;
    // SAFETY: both buffers contain a single NUL-terminated UTF-16 path and remain
    // live for this synchronous API; the flags are valid for a same-volume rename.
    let ok = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// A synchronous, exclusively created staging file that can publish its contents by handle.
pub struct StagedFile(File);

impl StagedFile {
    /// Creates a new file without write or delete sharing, so its identity and parent stay fixed.
    pub fn create(path: &Path) -> io::Result<Self> {
        use windows_sys::Win32::Foundation::GENERIC_WRITE;
        use windows_sys::Win32::Storage::FileSystem::DELETE;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE | DELETE)
            .share_mode(0)
            .open(path)
            .map(Self)
    }

    /// The open file, for writing and flushing the staged contents.
    pub fn file(&self) -> &File {
        &self.0
    }

    /// Atomically publishes this file under a new name in its own directory.
    /// Accepts one ASCII filename made from letters, digits, hyphens, underscores and dots.
    /// With `replace` false an existing destination is preserved.
    pub fn rename_in_parent(&self, name: &str, replace: bool) -> io::Result<()> {
        if name.is_empty()
            || name.len() > 255
            || name.ends_with('.')
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected one ordinary filename",
            ));
        }
        let mut info = Rename {
            flags: u32::from(replace),
            root: ptr::null_mut(),
            length: (name.len() * 2) as u32,
            name: [0; 255],
        };
        for (unit, ascii) in info.name.iter_mut().zip(name.bytes()) {
            *unit = u16::from(ascii);
        }
        let size = (std::mem::offset_of!(Rename, name) + info.length as usize)
            .max(std::mem::size_of::<FILE_RENAME_INFORMATION>());
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: our file keeps its handle live; both buffers are correctly aligned and live
        // through this synchronous call. Size covers precisely the initialized header and name.
        // A null RootDirectory and a single filename request a rename in the source directory.
        let result = unsafe {
            NtSetInformationFile(
                self.0.as_raw_handle(),
                &mut status,
                ptr::from_ref(&info).cast(),
                size as u32,
                FileRenameInformation,
            )
        };
        if result < 0 {
            // SAFETY: this conversion takes an NTSTATUS by value and accesses no caller memory.
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(result) } as i32,
            ));
        }
        Ok(())
    }
}
