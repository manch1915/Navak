//! Check an open file's hard links and the local volume holding it.
//!
//! A file written in place through a name it shares with another path changes that other
//! path too. A writer that must touch only the file it was asked about checks that the
//! file it opened has one name.

use std::fs::File;
use std::os::windows::io::AsRawHandle as _;

use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

use crate::Error;

/// Open the already checked file for reading while excluding writers and renames.
/// The existing handle determines the object. No path is looked up again.
///
/// # Errors
/// Returns the OS error if a writer is already open or the share mode cannot be granted.
pub fn hold_read_only(file: &File) -> Result<File, Error> {
    use std::os::windows::io::FromRawHandle as _;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_SHARE_READ, ReOpenFile};
    // SAFETY: the borrowed handle remains open. ReOpenFile returns a new owned handle.
    let result = unsafe { ReOpenFile(file.as_raw_handle(), FILE_GENERIC_READ, FILE_SHARE_READ, 0) };
    if result == INVALID_HANDLE_VALUE {
        return Err(Error::last_os_error("ReOpenFile"));
    }
    // SAFETY: Windows transferred ownership of this valid file handle to the caller.
    Ok(unsafe { File::from_raw_handle(result) })
}

/// The number of names (hard links) of the open `file`.
///
/// # Errors
/// [`Error::Os`] when Windows cannot say.
pub fn link_count(file: &File) -> Result<u32, Error> {
    // SAFETY: a plain-data struct of integers; all zeroes is a valid value.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file` is open for the duration of the call and `info` is a valid,
    // writable `BY_HANDLE_FILE_INFORMATION`.
    let done = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) };
    if done == 0 {
        return Err(Error::last_os_error("GetFileInformationByHandle"));
    }
    Ok(info.nNumberOfLinks)
}

/// Whether the drive letter denotes a fixed, removable or RAM drive.
pub fn is_local_drive(drive: u8) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    if !drive.is_ascii_alphabetic() {
        return false;
    }
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: root is a live, NUL-terminated UTF-16 drive root.
    let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
    local_drive_type(kind)
}

/// Checks the actual drive type and filesystem behind a DOS drive letter.
/// A mapped network share is rejected even if the server reports NTFS.
pub fn is_local_ntfs(drive: u8) -> Result<bool, Error> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;

    if !is_local_drive(drive) {
        return Ok(false);
    }
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    let mut fs_name = [0u16; 32];
    // SAFETY: root and the filesystem-name buffer live through the call. All other
    // outputs are optional and null; the supplied capacity is in UTF-16 code units.
    let done = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if done == 0 {
        return Err(Error::last_os_error("GetVolumeInformationW"));
    }
    Ok(fs_name[..5] == [b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0])
}

fn local_drive_type(kind: u32) -> bool {
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE,
    };
    matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_reader_refuses_a_writer_until_publication_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trust.toml");
        std::fs::write(&path, b"original").unwrap();
        let file = File::open(&path).unwrap();
        let writer = File::options().write(true).open(&path).unwrap();
        assert!(hold_read_only(&file).is_err());
        drop(writer);
        let held = hold_read_only(&file).unwrap();
        assert!(File::options().write(true).open(&path).is_err());
        drop(held);
        assert!(File::options().write(true).open(&path).is_ok());
    }

    #[test]
    fn a_network_drive_letter_is_not_an_eligible_local_volume() {
        use windows_sys::Win32::System::WindowsProgramming::{
            DRIVE_FIXED, DRIVE_REMOTE, DRIVE_UNKNOWN,
        };
        assert!(local_drive_type(DRIVE_FIXED));
        assert!(!local_drive_type(DRIVE_REMOTE));
        assert!(!local_drive_type(DRIVE_UNKNOWN));
    }

    #[test]
    fn a_hard_link_should_add_a_name_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.txt");
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(link_count(&File::open(&path).unwrap()).unwrap(), 1);

        std::fs::hard_link(&path, dir.path().join("two.txt")).unwrap();

        assert_eq!(link_count(&File::open(&path).unwrap()).unwrap(), 2);
    }
}
