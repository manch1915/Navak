//! Copy and verify an open file's macOS access permissions.

use std::ffi::{c_int, c_uint, c_void};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::ptr::{self, NonNull};

// Darwin sys/acl.h. The extended ACL is ordered and includes inheritance flags.
const ACL_TYPE_EXTENDED: c_uint = 0x100;
unsafe extern "C" {
    fn acl_get_fd_np(fd: c_int, acl_type: c_uint) -> *mut c_void;
    fn acl_size(acl: *mut c_void) -> isize;
    fn acl_copy_ext(buffer: *mut c_void, acl: *mut c_void, size: isize) -> isize;
    fn acl_free(object: *mut c_void) -> c_int;
}

struct Acl(NonNull<c_void>);

impl Drop for Acl {
    fn drop(&mut self) {
        // SAFETY: this is the allocation obtained from acl_get_fd_np.
        unsafe { acl_free(self.0.as_ptr()) };
    }
}

fn acl_bytes(file: &File) -> io::Result<Option<(usize, Vec<u64>)>> {
    // SAFETY: the file descriptor remains open, and the ACL type is valid on Darwin.
    let pointer = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    let Some(pointer) = NonNull::new(pointer) else {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            _ => Err(error),
        };
    };
    let acl = Acl(pointer);
    // SAFETY: the owned ACL is live until this function returns.
    let size = unsafe { acl_size(acl.0.as_ptr()) };
    if size < 0 {
        return Err(io::Error::last_os_error());
    }
    let length = size as usize;
    let mut words = vec![0u64; length.div_ceil(size_of::<u64>())];
    // SAFETY: the aligned buffer has room for size bytes of the external representation.
    if unsafe { acl_copy_ext(words.as_mut_ptr().cast(), acl.0.as_ptr(), size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some((length, words)))
}

/// Reproduce owner, group, mode and extended ACL on the completed staging file.
/// Return an error if the operating system cannot reproduce the original access.
pub fn preserve(source: &File, staged: &File) -> io::Result<()> {
    let original = source.metadata()?;
    let target = staged.metadata()?;
    let access = acl_bytes(source)?;
    if original.uid() != target.uid() || original.gid() != target.gid() {
        let uid = if original.uid() == target.uid() {
            u32::MAX
        } else {
            original.uid()
        };
        let gid = if original.gid() == target.gid() {
            u32::MAX
        } else {
            original.gid()
        };
        // SAFETY: the descriptor stays open. Darwin treats -1 as "keep this field".
        if unsafe { libc::fchown(staged.as_raw_fd(), uid, gid) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if acl_bytes(staged)? != access {
        // SAFETY: both descriptors stay open; a null state requests default handling.
        // Only the ACL is copied; the staged bytes and their timestamps belong to this signature.
        if unsafe {
            libc::fcopyfile(
                source.as_raw_fd(),
                staged.as_raw_fd(),
                ptr::null_mut(),
                libc::COPYFILE_ACL,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    staged.set_permissions(original.permissions())?;
    let actual = staged.metadata()?;
    if (actual.uid(), actual.gid(), actual.mode())
        != (original.uid(), original.gid(), original.mode())
        || acl_bytes(staged)? != access
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cannot preserve access to the existing signature",
        ));
    }
    Ok(())
}
