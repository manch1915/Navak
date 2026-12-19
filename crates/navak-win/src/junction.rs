//! Directory junctions (NTFS mount points).
//!
//! A junction makes one directory appear at a second place on the same machine. Unlike a
//! symbolic link, creating one needs no privilege and no developer mode, which is why the
//! worktree code uses it to share cache directories such as `node_modules` between copies of
//! a repository.
//!
//! Removing a junction removes only the link: [`remove`] deletes the reparse point with
//! `RemoveDirectoryW` and never looks inside it, so the files of the target stay where they
//! are.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Component, Path, Prefix};
use std::ptr;

use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::Error;

/// `FSCTL_SET_REPARSE_POINT` from `winioctl.h`.
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
/// `IO_REPARSE_TAG_MOUNT_POINT` from `winnt.h`: the tag of a junction.
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
/// `MAXIMUM_REPARSE_DATA_BUFFER_SIZE` from `winnt.h`.
const MAX_REPARSE_BUFFER: usize = 16 * 1024;
/// `FILE_FLAG_OPEN_REPARSE_POINT`: open the link itself, not what it points to.
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
/// `FILE_FLAG_BACKUP_SEMANTICS`: needed to open a directory handle.
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
/// `FILE_ATTRIBUTE_REPARSE_POINT`.
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
/// `FILE_ATTRIBUTE_DIRECTORY`.
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;

/// Creates a junction at `link` that points to the directory `target`.
///
/// `link` must not exist yet; its parent must. `target` must be an existing directory on a
/// local drive (a junction cannot point to a network share). On failure nothing is left at
/// `link`.
pub fn create(link: &Path, target: &Path) -> Result<(), Error> {
    let target = fs::canonicalize(target).map_err(|source| Error::Os {
        api: "GetFinalPathNameByHandleW",
        source,
    })?;
    if !target.is_dir() {
        return Err(Error::InvalidArgument {
            reason: "a junction target must be a directory",
        });
    }
    let print_name = local_drive_path(&target)?;
    let mut substitute = String::from(r"\??\");
    substitute.push_str(&print_name);
    let buffer = mount_point_buffer(&substitute, &print_name)?;

    fs::create_dir(link).map_err(|source| Error::Os {
        api: "CreateDirectoryW",
        source,
    })?;
    if let Err(error) = set_mount_point(link, &buffer) {
        // The empty directory is ours: created a moment ago and not yet a junction.
        let _ = fs::remove_dir(link);
        return Err(error);
    }
    Ok(())
}

/// Turns the existing empty directory `dir` into a junction to the directory `target`, in
/// place: the directory keeps its identity, only what it leads to changes. Anyone allowed to
/// write to an empty directory can do this, also while others hold it open.
pub fn mount_existing(dir: &Path, target: &Path) -> Result<(), Error> {
    let target = fs::canonicalize(target).map_err(|source| Error::Os {
        api: "GetFinalPathNameByHandleW",
        source,
    })?;
    let print_name = local_drive_path(&target)?;
    let mut substitute = String::from(r"\??\");
    substitute.push_str(&print_name);
    let buffer = mount_point_buffer(&substitute, &print_name)?;
    set_mount_point(dir, &buffer)
}

/// Whether `path` itself is a junction or a directory symbolic link (any reparse point on a
/// directory). Does not follow the link. A missing path is `Ok(false)`.
pub fn is_link_dir(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let attributes = meta.file_attributes();
            Ok(attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
                && attributes & FILE_ATTRIBUTE_DIRECTORY != 0)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(Error::Os {
            api: "GetFileAttributesExW",
            source,
        }),
    }
}

/// Removes the junction (or directory symbolic link) at `path` without entering it: the
/// directory it points to and its files are untouched.
///
/// Refuses anything that is not a directory reparse point, so a real directory is never
/// deleted by mistake.
pub fn remove(path: &Path) -> Result<(), Error> {
    if !is_link_dir(path)? {
        return Err(Error::InvalidArgument {
            reason: "not a junction or directory link",
        });
    }
    // `RemoveDirectoryW` on a reparse point deletes the reparse point itself and does not
    // follow it, which is exactly the "only the link" behaviour wanted here.
    fs::remove_dir(path).map_err(|source| Error::Os {
        api: "RemoveDirectoryW",
        source,
    })
}

/// `C:\dir\sub` for a verbatim `\\?\C:\dir\sub` or a plain `C:\dir\sub`; rejects UNC and
/// device paths, which a junction cannot point to.
fn local_drive_path(path: &Path) -> Result<String, Error> {
    let mut components = path.components();
    match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(letter) | Prefix::Disk(letter) => {
                let mut out = format!("{}:", char::from(letter));
                for component in components {
                    match component {
                        Component::RootDir => {}
                        Component::Normal(part) => {
                            out.push('\\');
                            out.push_str(part.to_str().ok_or(Error::InvalidArgument {
                                reason: "junction target is not valid Unicode",
                            })?);
                        }
                        _ => {
                            return Err(Error::InvalidArgument {
                                reason: "junction target is not a plain absolute path",
                            });
                        }
                    }
                }
                if out.len() == 2 {
                    out.push('\\');
                }
                Ok(out)
            }
            _ => Err(Error::InvalidArgument {
                reason: "a junction can only point to a local drive",
            }),
        },
        _ => Err(Error::InvalidArgument {
            reason: "junction target must be absolute",
        }),
    }
}

/// The `REPARSE_DATA_BUFFER` of a mount point, as UTF-16 units (which keeps the 2-byte
/// alignment of the structure). Layout: tag (u32), data length (u16), reserved (u16),
/// substitute offset, substitute length, print offset, print length (u16 each, in bytes),
/// then both names, each followed by a terminating null.
fn mount_point_buffer(substitute: &str, print: &str) -> Result<Vec<u16>, Error> {
    let substitute: Vec<u16> = std::ffi::OsStr::new(substitute).encode_wide().collect();
    let print: Vec<u16> = std::ffi::OsStr::new(print).encode_wide().collect();
    let substitute_bytes = u16::try_from(substitute.len() * 2).map_err(|_| too_long_err())?;
    let print_bytes = u16::try_from(print.len() * 2).map_err(|_| too_long_err())?;
    // Four u16 name fields, then both names with their nulls.
    let data_len = 8 + (substitute.len() + 1 + print.len() + 1) * 2;
    if 8 + data_len > MAX_REPARSE_BUFFER {
        return Err(too_long_err());
    }
    let data_len = u16::try_from(data_len).map_err(|_| too_long_err())?;
    let mut buffer = Vec::with_capacity(4 + data_len as usize / 2);
    // Little-endian u32 split into two u16 units.
    buffer.push((IO_REPARSE_TAG_MOUNT_POINT & 0xFFFF) as u16);
    buffer.push((IO_REPARSE_TAG_MOUNT_POINT >> 16) as u16);
    buffer.push(data_len);
    buffer.push(0);
    buffer.push(0);
    buffer.push(substitute_bytes);
    buffer.push(substitute_bytes + 2);
    buffer.push(print_bytes);
    buffer.extend_from_slice(&substitute);
    buffer.push(0);
    buffer.extend_from_slice(&print);
    buffer.push(0);
    Ok(buffer)
}

fn too_long_err() -> Error {
    Error::InvalidArgument {
        reason: "junction target path is too long",
    }
}

/// Turns the empty directory `link` into a mount point described by `buffer`.
fn set_mount_point(link: &Path, buffer: &[u16]) -> Result<(), Error> {
    let directory = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(link)
        .map_err(|source| Error::Os {
            api: "CreateFileW",
            source,
        })?;
    let in_len = u32::try_from(std::mem::size_of_val(buffer)).map_err(|_| too_long_err())?;
    let mut returned = 0u32;
    // SAFETY: `directory` is an open directory handle that lives until the end of this
    // function; the input pointer and length describe `buffer`, which is borrowed for the
    // whole call; no output buffer is passed (null, length 0); `returned` is a valid u32;
    // the call is synchronous (no OVERLAPPED), so nothing is used after it returns.
    let ok = unsafe {
        DeviceIoControl(
            directory.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            in_len,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(Error::last_os_error("DeviceIoControl"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_verbatim_disk_path_should_lose_its_prefix() {
        let path = Path::new(r"\\?\C:\Users\me\node_modules");
        assert_eq!(
            local_drive_path(path).ok().as_deref(),
            Some(r"C:\Users\me\node_modules")
        );
    }

    #[test]
    fn a_network_share_should_be_refused() {
        assert!(local_drive_path(Path::new(r"\\?\UNC\server\share\dir")).is_err());
        assert!(local_drive_path(Path::new(r"\\server\share\dir")).is_err());
        assert!(local_drive_path(Path::new(r"relative\dir")).is_err());
    }

    #[test]
    fn the_buffer_should_carry_both_names_with_their_offsets() {
        let buffer = mount_point_buffer(r"\??\C:\a", r"C:\a").unwrap_or_default();
        // tag
        assert_eq!(buffer[0], 0x0003);
        assert_eq!(buffer[1], 0xA000);
        // substitute: 8 units = 16 bytes at offset 0; print at 18, 4 units = 8 bytes.
        assert_eq!(&buffer[4..8], &[0, 16, 18, 8]);
        // data length = 8 + (8 + 1 + 4 + 1) * 2
        assert_eq!(buffer[2], 36);
        assert_eq!(buffer.len() * 2, 8 + 36);
    }
}
