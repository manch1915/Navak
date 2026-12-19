//! Files only the current user may open.
//!
//! [`create_private`] creates a file whose access list has, from its first moment, one
//! entry: full access for the user this process runs as; [`restrict_to_current_user`]
//! gives an existing file that list. Inherited entries are cut off, so neither the folder's
//! entries (another user's, a group's, an administrator's) nor a later change of the folder
//! reach the file. Meant for short-lived files that hold something only this user's
//! processes should read, such as a token handed to a child process by path.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, DACL_SECURITY_INFORMATION,
    GetLengthSid, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
    SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SECURITY_NT_AUTHORITY, SID, SetFileSecurityW,
    SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_READ_DATA, FILE_WRITE_DATA, READ_CONTROL, SYNCHRONIZE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::Error;

/// `FILE_ALL_ACCESS`: every right on a file.
const FILE_ALL_ACCESS: u32 = 0x001F_01FF;

/// `SECURITY_DESCRIPTOR_REVISION`.
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

/// The `TOKEN_USER` of this process, in a buffer aligned for it.
fn current_user() -> Result<Vec<u64>, Error> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `GetCurrentProcess` returns a pseudo handle that needs no closing;
    // `OpenProcessToken` writes a fresh handle into `token` on success.
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
    if opened == 0 {
        return Err(Error::last_os_error("OpenProcessToken"));
    }
    // SAFETY: the handle was just returned to us by `OpenProcessToken` and nothing else owns it.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut needed = 0u32;
    // SAFETY: a size query: no buffer, only `needed` is written. It fails with
    // `ERROR_INSUFFICIENT_BUFFER`, which is expected.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &raw mut needed,
        );
    }
    if needed == 0 {
        return Err(Error::last_os_error("GetTokenInformation"));
    }
    let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
    let mut buffer = vec![0u64; words];
    let length = u32::try_from(words * std::mem::size_of::<u64>()).unwrap_or(u32::MAX);
    // SAFETY: `buffer` is writable for `length` bytes and aligned for `TOKEN_USER`.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &raw mut needed,
        )
    };
    if read == 0 {
        return Err(Error::last_os_error("GetTokenInformation"));
    }
    Ok(buffer)
}

/// The SID inside a `TOKEN_USER` buffer from [`current_user`]; it points into `buffer`.
fn user_sid(buffer: &[u64]) -> PSID {
    let user = buffer.as_ptr().cast::<TOKEN_USER>();
    // SAFETY: `buffer` holds a `TOKEN_USER` written by `GetTokenInformation`.
    unsafe { (*user).User.Sid }
}

/// A path as a NUL-terminated wide string; refuses one with a NUL character.
fn wide_path(path: &Path) -> Result<Vec<u16>, Error> {
    let wide: Vec<u16> = OsStr::new(path).encode_wide().chain([0]).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return Err(Error::InvalidArgument {
            reason: "the path contains a NUL character",
        });
    }
    Ok(wide)
}

/// Runs `with` on a security descriptor owned by the current user whose access list has one
/// entry, full access for that user, protected from inherited entries. The descriptor and
/// its list live only for the call. Calls that apply only the access list of a descriptor,
/// like [`restrict_to_current_user`], leave the owner as it was.
pub(crate) fn with_user_only_descriptor<T>(
    with: impl FnOnce(PSECURITY_DESCRIPTOR) -> Result<T, Error>,
) -> Result<T, Error> {
    with_descriptor(DescriptorPolicy::UserOnly, with)
}

pub(crate) enum DescriptorPolicy {
    UserOnly,
    EnginePipe,
}

pub(crate) fn with_descriptor<T>(
    policy: DescriptorPolicy,
    with: impl FnOnce(PSECURITY_DESCRIPTOR) -> Result<T, Error>,
) -> Result<T, Error> {
    let user = current_user()?;
    let sid = user_sid(&user);
    // SAFETY: `sid` is a valid SID inside `user`, which outlives this call.
    let sid_len = unsafe { GetLengthSid(sid) } as usize;
    let ace_prefix = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
    let mut acl_len = std::mem::size_of::<ACL>() + ace_prefix + sid_len;
    // S-1-5-18 (LocalSystem), with one subauthority, fits exactly in a SID.
    let mut system = SID {
        Revision: 1,
        SubAuthorityCount: 1,
        IdentifierAuthority: SECURITY_NT_AUTHORITY,
        SubAuthority: [18],
    };
    let (owner_rights, system_rights) = match policy {
        DescriptorPolicy::UserOnly => (FILE_ALL_ACCESS, None),
        DescriptorPolicy::EnginePipe => {
            acl_len += ace_prefix + std::mem::size_of::<SID>();
            // GENERIC_WRITE includes FILE_CREATE_PIPE_INSTANCE. Only the server needs it.
            (
                FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                Some(FILE_READ_DATA | FILE_WRITE_DATA | READ_CONTROL | SYNCHRONIZE),
            )
        }
    };
    let mut acl_buffer = vec![0u32; acl_len.div_ceil(std::mem::size_of::<u32>())];
    let acl = acl_buffer.as_mut_ptr().cast::<ACL>();
    let acl_size = u32::try_from(acl_buffer.len() * std::mem::size_of::<u32>()).map_err(|_| {
        Error::InvalidArgument {
            reason: "the access list is too large",
        }
    })?;
    // SAFETY: `acl` points at `acl_size` writable bytes aligned for `ACL`.
    if unsafe { InitializeAcl(acl, acl_size, ACL_REVISION) } == 0 {
        return Err(Error::last_os_error("InitializeAcl"));
    }
    // SAFETY: the initialized ACL has room for the owner's valid SID.
    if unsafe { AddAccessAllowedAce(acl, ACL_REVISION, owner_rights, sid) } == 0 {
        return Err(Error::last_os_error("AddAccessAllowedAce"));
    }
    if let Some(rights) = system_rights {
        // SAFETY: the ACL also has room for this complete, aligned LocalSystem SID.
        let added =
            unsafe { AddAccessAllowedAce(acl, ACL_REVISION, rights, (&raw mut system).cast()) };
        if added == 0 {
            return Err(Error::last_os_error("AddAccessAllowedAce"));
        }
    }
    // SAFETY: an all-zero `SECURITY_DESCRIPTOR` is a valid starting value; it is initialized
    // by `InitializeSecurityDescriptor` right after.
    let mut descriptor: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let descriptor_ptr: PSECURITY_DESCRIPTOR = (&raw mut descriptor).cast();
    // SAFETY: `descriptor_ptr` points at a `SECURITY_DESCRIPTOR` that lives until the end of
    // this function.
    if unsafe { InitializeSecurityDescriptor(descriptor_ptr, SECURITY_DESCRIPTOR_REVISION) } == 0 {
        return Err(Error::last_os_error("InitializeSecurityDescriptor"));
    }
    // SAFETY: the descriptor was initialized; `acl` (in `acl_buffer`) stays alive until the
    // end of this function, after `with` used the descriptor.
    if unsafe { SetSecurityDescriptorDacl(descriptor_ptr, 1, acl, 0) } == 0 {
        return Err(Error::last_os_error("SetSecurityDescriptorDacl"));
    }
    // Named explicitly: an elevated process would otherwise make the Administrators group
    // the owner, and a pipe client tells its own user's pipe by the owner. A process may
    // always name its own user as owner.
    // SAFETY: the descriptor was initialized; `sid` (in `user`) stays alive until the end of
    // this function, after `with` used the descriptor.
    if unsafe { SetSecurityDescriptorOwner(descriptor_ptr, sid, 0) } == 0 {
        return Err(Error::last_os_error("SetSecurityDescriptorOwner"));
    }
    // Both `SetFileSecurityW` and `CreateFileW` take the protection from the descriptor's
    // control bits.
    // SAFETY: the descriptor was initialized above.
    let protected = unsafe {
        SetSecurityDescriptorControl(descriptor_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
    };
    if protected == 0 {
        return Err(Error::last_os_error("SetSecurityDescriptorControl"));
    }
    let result = with(descriptor_ptr);
    drop(acl_buffer);
    result
}

/// Gives `path` an access list with one entry, full access for the current user, and cuts
/// off inherited entries. The file must exist. A handle opened before keeps the rights it
/// was opened with, so a file can be created, restricted, and then written through the
/// same handle. A new file is better made with [`create_private`], which leaves no moment
/// in which it has the folder's entries.
///
/// # Errors
/// [`Error::Os`] naming the Win32 call that failed; [`Error::InvalidArgument`] for a path
/// with a NUL character.
pub fn restrict_to_current_user(path: &Path) -> Result<(), Error> {
    let wide = wide_path(path)?;
    with_user_only_descriptor(|descriptor| {
        // SAFETY: `wide` is a NUL-terminated path; the descriptor and its list are valid
        // for this call.
        let set = unsafe {
            SetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor,
            )
        };
        if set == 0 {
            return Err(Error::last_os_error("SetFileSecurityW"));
        }
        Ok(())
    })
}

/// Creates `path`, which must not exist yet, as a file only the current user may open:
/// its access list (one entry, full access for this user, no inherited entries) is given
/// when the file is created, so no other user or group can open it at any moment. The
/// file is open for reading and writing and shared with nobody while the handle lives.
///
/// # Errors
/// [`Error::Os`] naming `CreateFileW` when the file exists or cannot be created, or the
/// Win32 call that failed building the access list; [`Error::InvalidArgument`] for a path
/// with a NUL character.
pub fn create_private(path: &Path) -> Result<std::fs::File, Error> {
    let wide = wide_path(path)?;
    with_user_only_descriptor(|descriptor| {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        // SAFETY: `wide` is a NUL-terminated path; `attributes` and the descriptor it points
        // at are valid for this call; no template file. `CREATE_NEW` fails on an existing
        // file instead of opening it.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                &raw const attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(Error::last_os_error("CreateFileW"));
        }
        // SAFETY: `CreateFileW` returned a fresh, valid handle that nothing else owns.
        Ok(unsafe { std::fs::File::from_raw_handle(handle) })
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use windows_sys::Win32::Security::{
        ACE_HEADER, EqualSid, GetAce, GetFileSecurityW, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl,
    };

    use super::*;

    /// The access list of `path`: whether it is protected, and each entry's SID equals
    /// the current user's.
    fn access_list(path: &Path) -> (bool, Vec<bool>) {
        let wide: Vec<u16> = OsStr::new(path).encode_wide().chain([0]).collect();
        let mut needed = 0u32;
        // SAFETY: a size query.
        unsafe {
            GetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                0,
                &raw mut needed,
            );
        }
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        // SAFETY: `buffer` is writable for at least `needed` bytes.
        let read = unsafe {
            GetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION,
                buffer.as_mut_ptr().cast(),
                u32::try_from(buffer.len() * 8).unwrap(),
                &raw mut needed,
            )
        };
        assert_ne!(read, 0, "{}", std::io::Error::last_os_error());
        let descriptor = buffer.as_mut_ptr().cast();
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: `descriptor` was filled by `GetFileSecurityW`.
        unsafe { GetSecurityDescriptorControl(descriptor, &raw mut control, &raw mut revision) };
        let (mut present, mut defaulted) = (0, 0);
        let mut acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: as above.
        unsafe {
            GetSecurityDescriptorDacl(
                descriptor,
                &raw mut present,
                &raw mut acl,
                &raw mut defaulted,
            )
        };
        assert!(present != 0 && !acl.is_null());
        let user = current_user().unwrap();
        // SAFETY: `acl` points into `buffer`.
        let count = unsafe { (*acl).AceCount };
        let mine = (0..u32::from(count))
            .map(|index| {
                let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
                // SAFETY: `index` is below the entry count.
                unsafe { GetAce(acl, index, &raw mut ace) };
                let header = ace.cast::<ACE_HEADER>();
                // SAFETY: every entry starts with a header; an allowed entry holds its SID
                // after the header and the mask.
                let sid = unsafe {
                    assert_eq!((*header).AceType, 0, "an access-allowed entry");
                    ace.cast::<u8>().add(std::mem::size_of::<ACE_HEADER>() + 4)
                };
                // SAFETY: both are valid SIDs.
                unsafe { EqualSid(sid.cast(), user_sid(&user)) != 0 }
            })
            .collect();
        (control & SE_DACL_PROTECTED != 0, mine)
    }

    #[test]
    fn a_restricted_file_should_list_only_the_current_user_and_stay_writable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ticket");
        let mut file = std::fs::File::create_new(&path).unwrap();
        let before = access_list(&path);

        restrict_to_current_user(&path).unwrap();
        file.write_all(b"token").unwrap();
        drop(file);

        assert!(before.1.len() > 1 || !before.0, "{before:?}");
        assert_eq!(access_list(&path), (true, vec![true]));
        assert_eq!(std::fs::read(&path).unwrap(), b"token");
    }

    #[test]
    fn a_private_file_should_list_only_the_current_user_from_its_creation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ticket");
        // The folder's own entries: what a file made the usual way inherits.
        let inherited = {
            let probe = dir.path().join("probe");
            std::fs::File::create_new(&probe).unwrap();
            access_list(&probe)
        };

        let mut file = create_private(&path).unwrap();
        // Looked at before anything is written or changed: as it was created.
        let created = access_list(&path);
        file.write_all(b"token").unwrap();
        drop(file);
        let again = create_private(&path).unwrap_err();

        assert!(inherited.1.len() > 1 || !inherited.0, "{inherited:?}");
        assert_eq!(created, (true, vec![true]));
        assert_eq!(std::fs::read(&path).unwrap(), b"token");
        assert!(
            matches!(
                again,
                Error::Os {
                    api: "CreateFileW",
                    ..
                }
            ),
            "{again}"
        );
    }

    #[test]
    fn a_missing_file_should_fail() {
        let dir = tempfile::tempdir().unwrap();

        let err = restrict_to_current_user(&dir.path().join("missing")).unwrap_err();

        assert!(
            matches!(
                err,
                Error::Os {
                    api: "SetFileSecurityW",
                    ..
                }
            ),
            "{err}"
        );
    }
}
