//! Who may serve and open a named pipe.
//!
//! [`create_owner_only_pipe`] creates a pipe instance owned by the user this process runs as,
//! whose access list has one entry, full access for that user, so no other user can open it
//! or create another instance under the same name. [`object_owner`] reads the owner of the
//! pipe a client opened and [`is_owned_by_current_user`] judges it, so a client can refuse a
//! pipe it did not expect before sending anything; [`client_options`] opens a pipe so that
//! its server can identify the client but not act as it. [`access_list`] reads the access
//! list of any kernel object.
//! [`create_engine_pipe`] also grants LocalSystem client I/O on the engine transport.

use std::fmt;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};

use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetKernelObjectSecurity, GetLengthSid,
    GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    GetTokenInformation, IsValidSid, OWNER_SECURITY_INFORMATION, PSID, SE_DACL_PROTECTED,
    SECURITY_ATTRIBUTES, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::Error;
use crate::file_access::{DescriptorPolicy, with_descriptor};

/// `ACCESS_ALLOWED_ACE_TYPE`.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

/// A Windows security identifier, copied out of the structure it came from.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Sid(Vec<u8>);

impl Sid {
    /// A SID from its binary form; `None` unless `bytes` is exactly one well-formed SID.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let count = usize::from(*bytes.get(1)?);
        (bytes.first() == Some(&1) && bytes.len() == 8 + 4 * count).then(|| Self(bytes.to_vec()))
    }

    /// The binary form.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Copies the SID at `sid`.
    ///
    /// # Safety
    /// `sid` must point at a valid SID that stays alive for the call.
    unsafe fn copy_from(sid: PSID) -> Result<Self, Error> {
        // SAFETY: the caller guarantees `sid` points at a SID.
        if unsafe { IsValidSid(sid) } == 0 {
            return Err(Error::InvalidArgument {
                reason: "not a valid SID",
            });
        }
        // SAFETY: as above; a valid SID reports its own length.
        let len = unsafe { GetLengthSid(sid) } as usize;
        // SAFETY: `GetLengthSid` said `len` bytes at `sid` belong to the SID.
        let bytes = unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), len) };
        Ok(Self(bytes.to_vec()))
    }
}

/// The usual `S-1-5-21-…` text form.
impl fmt::Display for Sid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = &self.0;
        let authority = bytes[2..8]
            .iter()
            .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
        write!(f, "S-{}-{authority}", bytes[0])?;
        for chunk in bytes[8..].as_chunks::<4>().0 {
            write!(f, "-{}", u32::from_le_bytes(*chunk))?;
        }
        Ok(())
    }
}

impl fmt::Debug for Sid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sid({self})")
    }
}

/// The user of an access token.
fn token_user(token: &OwnedHandle) -> Result<Sid, Error> {
    let buffer = token_information(token, TokenUser)?;
    let user = buffer.as_ptr().cast::<TOKEN_USER>();
    // SAFETY: `buffer` holds a `TOKEN_USER` written by `GetTokenInformation`; its SID points
    // into `buffer`, which is alive for the copy.
    unsafe { Sid::copy_from((*user).User.Sid) }
}

/// The owner an access token gives the objects its process creates without naming one.
#[cfg(test)]
fn token_owner(token: &OwnedHandle) -> Result<Sid, Error> {
    use windows_sys::Win32::Security::{TOKEN_OWNER, TokenOwner};
    let buffer = token_information(token, TokenOwner)?;
    let owner = buffer.as_ptr().cast::<TOKEN_OWNER>();
    // SAFETY: `buffer` holds a `TOKEN_OWNER` written by `GetTokenInformation`; its SID points
    // into `buffer`, which is alive for the copy.
    unsafe { Sid::copy_from((*owner).Owner) }
}

/// The `class` information of an access token, in a buffer aligned for any of its structures.
fn token_information(
    token: &OwnedHandle,
    class: TOKEN_INFORMATION_CLASS,
) -> Result<Vec<u64>, Error> {
    let mut needed = 0u32;
    // SAFETY: a size query: no buffer, only `needed` is written. It fails with
    // `ERROR_INSUFFICIENT_BUFFER`, which is expected.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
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
    // SAFETY: `buffer` is writable for `length` bytes and aligned to 8 bytes, enough for
    // every token information structure.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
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

/// The token of `process`, open for reading.
fn process_token(process: HANDLE) -> Result<OwnedHandle, Error> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `process` is a valid process handle for the call; `OpenProcessToken` writes a
    // fresh handle into `token` on success.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(Error::last_os_error("OpenProcessToken"));
    }
    // SAFETY: the handle was just returned to us and nothing else owns it.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// The user this process runs as.
///
/// # Errors
/// [`Error::Os`] naming the Win32 call that failed.
pub fn current_user() -> Result<Sid, Error> {
    // SAFETY: `GetCurrentProcess` returns a pseudo handle that needs no closing.
    let token = process_token(unsafe { GetCurrentProcess() })?;
    token_user(&token)
}

/// Verify the user SID, Windows session ID and integrity before reading a held process's UI.
pub(crate) fn desktop_readable(process: BorrowedHandle<'_>) -> Result<bool, Error> {
    use windows_sys::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, IsValidSid, TOKEN_MANDATORY_LABEL,
        TokenIntegrityLevel, TokenSessionId,
    };
    fn attributes(token: &OwnedHandle) -> Result<(u32, u32), Error> {
        let session = token_information(token, TokenSessionId)?;
        let label = token_information(token, TokenIntegrityLevel)?;
        if std::mem::size_of_val(session.as_slice()) < size_of::<u32>()
            || std::mem::size_of_val(label.as_slice()) < size_of::<TOKEN_MANDATORY_LABEL>()
        {
            return Err(Error::InvalidArgument {
                reason: "incomplete process token data",
            });
        }
        // SAFETY: the OS populated both aligned buffers with the corresponding information
        // classes. The mandatory SID is borrowed from label and is checked before indexing.
        unsafe {
            let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            if sid.is_null() || IsValidSid(sid) == 0 {
                return Err(Error::InvalidArgument {
                    reason: "invalid integrity SID",
                });
            }
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return Err(Error::InvalidArgument {
                    reason: "missing integrity RID",
                });
            }
            Ok((
                *session.as_ptr().cast::<u32>(),
                *GetSidSubAuthority(sid, u32::from(count - 1)),
            ))
        }
    }
    let target = process_token(process.as_raw_handle())?;
    // SAFETY: this pseudo-handle identifies the calling process for a token query.
    let own = process_token(unsafe { GetCurrentProcess() })?;
    if token_user(&target)? != token_user(&own)? {
        return Ok(false);
    }
    let (target_session, target_integrity) = attributes(&target)?;
    let (own_session, own_integrity) = attributes(&own)?;
    Ok(target_session == own_session && target_integrity <= own_integrity)
}

/// Whether `owner`, the owner of an object, means the object was made by this user: it is
/// exactly the user this process runs as.
///
/// The default owner of this process's token is not accepted when it differs from the user.
/// An elevated process of an administrator gives its objects the Administrators group as
/// owner by default, and so does every elevated process of every other administrator of the
/// machine; trusting that group would trust them all. Servers this user runs therefore name
/// the owner explicitly (see [`create_owner_only_pipe`]).
///
/// # Errors
/// [`Error::Os`] naming the Win32 call that failed reading this process's token.
pub fn is_owned_by_current_user(owner: &Sid) -> Result<bool, Error> {
    Ok(*owner == current_user()?)
}

/// Options for opening a pipe as a client that let the server identify this user but not
/// act as it. The library already opens pipes this way by default; the flags are spelled
/// out so the guarantee does not depend on that default.
pub fn client_options() -> ClientOptions {
    let mut options = ClientOptions::new();
    // The call adds `SECURITY_SQOS_PRESENT` itself; it is named here so the intent survives
    // a change of the library default.
    options.security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION);
    options
}

/// The user the process `pid` runs as.
///
/// # Errors
/// [`Error::Os`] naming the Win32 call that failed, for example `OpenProcess` when the
/// process is gone or `OpenProcessToken` when its token may not be read.
pub fn process_user(pid: u32) -> Result<Sid, Error> {
    // SAFETY: no handle is inherited; the result is checked before use.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(Error::last_os_error("OpenProcess"));
    }
    // SAFETY: `OpenProcess` returned a fresh handle that nothing else owns.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    process_handle_user(process.as_handle())
}

/// Reads the primary user SID from an already-open process, preserving its identity
/// across checks even if the process exits.
///
/// # Errors
/// [`Error::Os`] if the token cannot be queried.
pub fn process_handle_user(process: BorrowedHandle<'_>) -> Result<Sid, Error> {
    token_user(&process_token(process.as_raw_handle())?)
}

/// The process id the system recorded for the server end of the pipe `client` is connected
/// to. Only a hint for messages: the process may have handed the pipe on and exited, and its
/// id may since belong to another process. [`object_owner`] is what tells who made the pipe.
///
/// # Errors
/// [`Error::Os`] naming `GetNamedPipeServerProcessId`.
pub fn pipe_server_process_id(client: BorrowedHandle<'_>) -> Result<u32, Error> {
    let mut pid = 0u32;
    // SAFETY: `client` is a live pipe handle for the call; `pid` is writable.
    if unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &raw mut pid) } == 0 {
        return Err(Error::last_os_error("GetNamedPipeServerProcessId"));
    }
    Ok(pid)
}

/// The owner of the object behind `handle`, which must have been opened with `READ_CONTROL`
/// (any handle opened for reading has it, a pipe client's included).
///
/// The owner is fixed when the object is created and only a holder of the restore or
/// take-ownership privilege can name another user as owner, so unlike the server's process
/// id it cannot be borrowed from a process of the expected user.
///
/// # Errors
/// [`Error::Os`] naming the Win32 call that failed; [`Error::InvalidArgument`] when the
/// object has no owner.
pub fn object_owner(handle: BorrowedHandle<'_>) -> Result<Sid, Error> {
    let mut buffer = object_security(handle, OWNER_SECURITY_INFORMATION)?;
    let descriptor = buffer.as_mut_ptr().cast();
    let mut owner: PSID = std::ptr::null_mut();
    let mut defaulted = 0;
    // SAFETY: `descriptor` was filled by `GetKernelObjectSecurity`; `owner` ends up pointing
    // into `buffer`.
    if unsafe { GetSecurityDescriptorOwner(descriptor, &raw mut owner, &raw mut defaulted) } == 0 {
        return Err(Error::last_os_error("GetSecurityDescriptorOwner"));
    }
    if owner.is_null() {
        return Err(Error::InvalidArgument {
            reason: "the object has no owner",
        });
    }
    // SAFETY: `owner` points at a SID inside `buffer`, which is alive for the copy.
    unsafe { Sid::copy_from(owner) }
}

/// The `info` parts of the security descriptor of the object behind `handle`, in a buffer
/// aligned for a descriptor.
fn object_security(handle: BorrowedHandle<'_>, info: u32) -> Result<Vec<u64>, Error> {
    let mut needed = 0u32;
    // SAFETY: a size query: no buffer, only `needed` is written.
    unsafe {
        GetKernelObjectSecurity(
            handle.as_raw_handle(),
            info,
            std::ptr::null_mut(),
            0,
            &raw mut needed,
        );
    }
    if needed == 0 {
        return Err(Error::last_os_error("GetKernelObjectSecurity"));
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    let length = u32::try_from(buffer.len() * 8).unwrap_or(u32::MAX);
    // SAFETY: `buffer` is writable for `length` bytes and aligned for a descriptor.
    let read = unsafe {
        GetKernelObjectSecurity(
            handle.as_raw_handle(),
            info,
            buffer.as_mut_ptr().cast(),
            length,
            &raw mut needed,
        )
    };
    if read == 0 {
        return Err(Error::last_os_error("GetKernelObjectSecurity"));
    }
    Ok(buffer)
}

/// Creates an instance of the pipe `name` with `options`, owned by the user this process
/// runs as and with an access list of one entry: full access for that user. Other users can
/// neither open the pipe nor create an instance of it, and a client can tell the pipe is this
/// user's by its owner (see [`object_owner`]), also when this process is elevated and would
/// otherwise give it the Administrators group as owner.
///
/// Must be called inside a Tokio runtime with I/O enabled, like
/// [`ServerOptions::create`].
///
/// # Errors
/// [`Error::Os`] naming `CreateNamedPipeW` with the OS error the pipe creation reported
/// (`ERROR_ACCESS_DENIED` when another process holds the name and `first_pipe_instance` is
/// set), or the Win32 call that failed building the access list.
pub fn create_owner_only_pipe(
    options: &ServerOptions,
    name: &str,
) -> Result<NamedPipeServer, Error> {
    create_pipe(options, name, DescriptorPolicy::UserOnly)
}

/// Creates a user-owned engine instance. The owner can open the duplex pipe or create
/// further instances. LocalSystem may exchange data and query the owner with an
/// explicitly requested client access mask.
///
/// # Errors
/// As [`create_owner_only_pipe`].
pub fn create_engine_pipe(options: &ServerOptions, name: &str) -> Result<NamedPipeServer, Error> {
    create_pipe(options, name, DescriptorPolicy::EnginePipe)
}

fn create_pipe(
    options: &ServerOptions,
    name: &str,
    policy: DescriptorPolicy,
) -> Result<NamedPipeServer, Error> {
    with_descriptor(policy, |descriptor| {
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        // SAFETY: `attributes` is a valid `SECURITY_ATTRIBUTES` whose descriptor lives for
        // the call, as `create_with_security_attributes_raw` requires.
        unsafe { options.create_with_security_attributes_raw(name, (&raw mut attributes).cast()) }
            .map_err(|source| Error::Os {
                api: "CreateNamedPipeW",
                source,
            })
    })
}

/// The access list of a kernel object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessList {
    /// Whether inherited entries are cut off.
    pub protected: bool,
    /// The SID of each entry, in order. Entries other than "access allowed" appear as `None`.
    pub allowed: Vec<Option<Sid>>,
}

/// Reads the access list of the object behind `handle`, which must have been opened with
/// `READ_CONTROL` (any handle opened for reading has it).
///
/// # Errors
/// [`Error::Os`] naming the Win32 call that failed; [`Error::InvalidArgument`] when the
/// object has no access list at all (anyone may open it).
pub fn access_list(handle: BorrowedHandle<'_>) -> Result<AccessList, Error> {
    let mut buffer = object_security(handle, DACL_SECURITY_INFORMATION)?;
    let descriptor = buffer.as_mut_ptr().cast();
    let (mut control, mut revision) = (0u16, 0u32);
    // SAFETY: `descriptor` was filled by `GetKernelObjectSecurity`.
    if unsafe { GetSecurityDescriptorControl(descriptor, &raw mut control, &raw mut revision) } == 0
    {
        return Err(Error::last_os_error("GetSecurityDescriptorControl"));
    }
    let (mut present, mut defaulted) = (0, 0);
    let mut acl: *mut ACL = std::ptr::null_mut();
    // SAFETY: as above; `acl` ends up pointing into `buffer`.
    let got = unsafe {
        GetSecurityDescriptorDacl(
            descriptor,
            &raw mut present,
            &raw mut acl,
            &raw mut defaulted,
        )
    };
    if got == 0 {
        return Err(Error::last_os_error("GetSecurityDescriptorDacl"));
    }
    if present == 0 || acl.is_null() {
        return Err(Error::InvalidArgument {
            reason: "the object has no access list",
        });
    }
    // SAFETY: `acl` points at a valid list inside `buffer`.
    let count = unsafe { (*acl).AceCount };
    let mut allowed = Vec::with_capacity(usize::from(count));
    for index in 0..u32::from(count) {
        let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `index` is below the entry count of a valid list.
        if unsafe { GetAce(acl, index, &raw mut ace) } == 0 {
            return Err(Error::last_os_error("GetAce"));
        }
        let header = ace.cast::<ACE_HEADER>();
        // SAFETY: every entry starts with a header.
        let kind = unsafe { (*header).AceType };
        if kind != ACCESS_ALLOWED_ACE_TYPE {
            allowed.push(None);
            continue;
        }
        // SAFETY: an access-allowed entry holds its SID right after the header and the
        // 4-byte mask, inside `buffer`.
        let sid = unsafe { ace.cast::<u8>().add(std::mem::size_of::<ACE_HEADER>() + 4) };
        // SAFETY: as above.
        allowed.push(Some(unsafe { Sid::copy_from(sid.cast()) }?));
    }
    Ok(AccessList {
        protected: control & SE_DACL_PROTECTED != 0,
        allowed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `S-1-5-18`, LocalSystem: a user no test runs as.
    const LOCAL_SYSTEM: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];

    /// `S-1-5-32-544`, BUILTIN\Administrators.
    const ADMINISTRATORS: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x20, 2, 0, 0];

    fn unique_pipe(test: &str) -> String {
        format!(r"\\.\pipe\navak-win-test-{}-{test}", std::process::id())
    }

    /// Looks up an allowed ACE in a test descriptor.
    ///
    /// # Safety
    /// The descriptor must be valid. The returned entry lives as long as its ACL.
    unsafe fn allowed_ace(
        descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
        index: u32,
    ) -> *mut windows_sys::Win32::Security::ACCESS_ALLOWED_ACE {
        let (mut present, mut defaulted) = (0, 0);
        let mut acl = std::ptr::null_mut();
        // SAFETY: the caller supplied a valid descriptor, and the outputs are writable.
        let got = unsafe {
            GetSecurityDescriptorDacl(
                descriptor,
                &raw mut present,
                &raw mut acl,
                &raw mut defaulted,
            )
        };
        assert_ne!(got, 0, "{}", std::io::Error::last_os_error());
        assert!(present != 0 && !acl.is_null());
        let mut entry = std::ptr::null_mut();
        // SAFETY: the descriptor has an ACL, and GetAce validates the index.
        let got = unsafe { GetAce(acl, index, &raw mut entry) };
        assert_ne!(got, 0, "{}", std::io::Error::last_os_error());
        // SAFETY: every ACE in the ACL starts with this header.
        let kind = unsafe { (*entry.cast::<ACE_HEADER>()).AceType };
        assert_eq!(kind, ACCESS_ALLOWED_ACE_TYPE);
        entry.cast()
    }

    /// Use the engine descriptor, removing only the owner's right to write pipe data.
    fn create_pipe_without_write_data(name: &str) -> NamedPipeServer {
        use windows_sys::Win32::Storage::FileSystem::FILE_WRITE_DATA;

        with_descriptor(DescriptorPolicy::EnginePipe, |descriptor| {
            // SAFETY: the fresh engine ACL is writable and has the owner's ACE first.
            unsafe { (*allowed_ace(descriptor, 0)).Mask &= !FILE_WRITE_DATA };

            let mut attributes = SECURITY_ATTRIBUTES {
                nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap(),
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let mut options = ServerOptions::new();
            options.first_pipe_instance(true);
            // SAFETY: the attributes, descriptor and modified ACL live through creation.
            let server = unsafe {
                options.create_with_security_attributes_raw(name, (&raw mut attributes).cast())
            };
            server.map_err(|source| Error::Os {
                api: "CreateNamedPipeW",
                source,
            })
        })
        .unwrap()
    }

    #[tokio::test]
    async fn a_pipe_client_should_open_for_writing_only_with_write_data_access() {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
        use windows_sys::Win32::Storage::FileSystem::FILE_WRITE_DATA;

        let allowed = unique_pipe("write-data-allowed");
        let denied = unique_pipe("write-data-denied");
        let _allowed_server =
            create_engine_pipe(ServerOptions::new().first_pipe_instance(true), &allowed).unwrap();
        let _denied_server = create_pipe_without_write_data(&denied);

        let mut client = OpenOptions::new();
        client
            .access_mode(FILE_WRITE_DATA)
            .security_qos_flags(SECURITY_IDENTIFICATION);
        let _owner = client.open(&allowed).unwrap();
        let error = client.open(&denied).unwrap_err();
        assert_eq!(
            error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED as i32),
            "{error}"
        );
    }

    #[tokio::test]
    async fn system_has_only_client_io_rights_on_the_engine_pipe() {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_DATA, FILE_WRITE_DATA, READ_CONTROL,
            SYNCHRONIZE,
        };

        let name = unique_pipe("engine-rights");
        let first =
            create_engine_pipe(ServerOptions::new().first_pipe_instance(true), &name).unwrap();
        let next = create_engine_pipe(&ServerOptions::new(), &name).unwrap();
        let owner = current_user().unwrap();
        let system = Sid::from_bytes(&LOCAL_SYSTEM).unwrap();
        for pipe in [&first, &next] {
            let list = access_list(pipe.as_handle()).unwrap();
            assert!(list.protected);
            assert_eq!(list.allowed, [Some(owner.clone()), Some(system.clone())]);
            let mut buffer = object_security(pipe.as_handle(), DACL_SECURITY_INFORMATION).unwrap();
            let descriptor = buffer.as_mut_ptr().cast();
            // SAFETY: the live buffer holds the kernel descriptor with the two ACEs checked above.
            let owner_rights = unsafe { (*allowed_ace(descriptor, 0)).Mask };
            // SAFETY: the second ACE, for LocalSystem, is in the same buffer.
            let system_rights = unsafe { (*allowed_ace(descriptor, 1)).Mask };
            assert_eq!(owner_rights, FILE_GENERIC_READ | FILE_GENERIC_WRITE);
            assert_eq!(
                system_rights,
                FILE_READ_DATA | FILE_WRITE_DATA | READ_CONTROL | SYNCHRONIZE
            );
        }
    }

    #[test]
    fn sids_should_compare_by_value_and_print_in_text_form() {
        let system = Sid::from_bytes(&LOCAL_SYSTEM).unwrap();
        let me = current_user().unwrap();

        assert_eq!(system.to_string(), "S-1-5-18");
        assert_eq!(system, Sid::from_bytes(&LOCAL_SYSTEM).unwrap());
        assert_ne!(me, system);
        assert_eq!(me, process_user(std::process::id()).unwrap());
        assert!(me.to_string().starts_with("S-1-5-"), "{me}");
        assert!(Sid::from_bytes(&LOCAL_SYSTEM[..11]).is_none());
        assert!(Sid::from_bytes(&[]).is_none());
    }

    #[tokio::test]
    async fn an_owner_only_pipe_should_list_only_its_user_and_report_it_to_a_client() {
        let name = unique_pipe("owner-only");
        let server =
            create_owner_only_pipe(ServerOptions::new().first_pipe_instance(true), &name).unwrap();
        let client = client_options().open(&name).unwrap();

        let list = access_list(server.as_handle()).unwrap();
        let owner = object_owner(client.as_handle()).unwrap();

        let me = current_user().unwrap();
        assert_eq!(
            list,
            AccessList {
                protected: true,
                allowed: vec![Some(me.clone())]
            }
        );
        assert_eq!(
            pipe_server_process_id(client.as_handle()).unwrap(),
            std::process::id()
        );
        // The user itself, not a group, even when the test runs elevated.
        assert_eq!(owner, me);
        assert!(is_owned_by_current_user(&owner).unwrap());
    }

    /// A pipe created without naming an owner gets the token's default owner: the user when
    /// the test runs unelevated, the Administrators group when it runs elevated. Only the
    /// first counts as this user's.
    #[tokio::test]
    async fn a_pipe_with_default_security_should_count_as_this_users_only_when_the_user_owns_it() {
        let name = unique_pipe("default-security");
        let _server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)
            .unwrap();
        let client = client_options().open(&name).unwrap();

        let owner = object_owner(client.as_handle()).unwrap();

        assert_eq!(
            is_owned_by_current_user(&owner).unwrap(),
            owner == current_user().unwrap(),
            "{owner}"
        );
    }

    /// An elevated process of an administrator gives its objects the Administrators group as
    /// default owner, and so does an elevated process of every other administrator; the
    /// group must not count as this user even then.
    #[test]
    fn the_administrators_group_should_not_count_as_this_user_even_as_the_default_owner() {
        let administrators = Sid::from_bytes(&ADMINISTRATORS).unwrap();
        // SAFETY: `GetCurrentProcess` returns a pseudo handle that needs no closing.
        let token = process_token(unsafe { GetCurrentProcess() }).unwrap();
        let default_owner = token_owner(&token).unwrap();
        let me = current_user().unwrap();

        assert_eq!(administrators.to_string(), "S-1-5-32-544");
        assert!(
            !is_owned_by_current_user(&administrators).unwrap(),
            "default owner {default_owner}"
        );
        assert_eq!(
            is_owned_by_current_user(&default_owner).unwrap(),
            default_owner == me,
            "{default_owner}"
        );
    }

    /// The server of a pipe opened with [`client_options`] may learn who the client is but
    /// gets a token it cannot act with.
    #[tokio::test]
    async fn a_server_should_only_identify_a_client_opened_with_client_options() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use windows_sys::Win32::Security::{
            RevertToSelf, SECURITY_IMPERSONATION_LEVEL, SecurityIdentification,
            TokenImpersonationLevel,
        };
        use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

        let name = unique_pipe("identify");
        let mut server =
            create_owner_only_pipe(ServerOptions::new().first_pipe_instance(true), &name).unwrap();
        let mut client = client_options().open(&name).unwrap();
        server.connect().await.unwrap();
        client.write_all(b"x").await.unwrap();
        let mut byte = [0u8; 1];
        server.read_exact(&mut byte).await.unwrap();

        // SAFETY: `server` is a connected pipe handle that has read from its client.
        let impersonating = unsafe { ImpersonateNamedPipeClient(server.as_raw_handle()) };
        assert_ne!(impersonating, 0, "{}", std::io::Error::last_os_error());
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo handle of this thread, which now impersonates; the token is
        // opened as this process so an identification token can be opened at all.
        let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &raw mut token) };
        let error = std::io::Error::last_os_error();
        // SAFETY: ends the impersonation started above on this thread.
        assert_ne!(unsafe { RevertToSelf() }, 0);
        assert_ne!(opened, 0, "{error}");
        // SAFETY: `OpenThreadToken` returned a fresh handle nothing else owns.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let buffer = token_information(&token, TokenImpersonationLevel).unwrap();
        // SAFETY: the buffer holds the `SECURITY_IMPERSONATION_LEVEL` just written.
        let level = unsafe { *buffer.as_ptr().cast::<SECURITY_IMPERSONATION_LEVEL>() };

        assert_eq!(level, SecurityIdentification);
    }

    #[test]
    fn ownership_should_be_refused_to_every_other_user_and_group() {
        let me = current_user().unwrap();
        let others = [
            Sid::from_bytes(&LOCAL_SYSTEM).unwrap(),
            // Everyone, S-1-1-0.
            Sid::from_bytes(&[1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]).unwrap(),
            // BUILTIN\Users, S-1-5-32-545.
            Sid::from_bytes(&[1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x21, 2, 0, 0]).unwrap(),
        ];

        assert!(is_owned_by_current_user(&me).unwrap());
        for other in &others {
            assert!(!is_owned_by_current_user(other).unwrap(), "{other}");
        }
    }

    /// A system file belongs to TrustedInstaller: a real object with another owner, which a
    /// test cannot create itself.
    #[test]
    fn the_owner_of_an_object_made_by_another_user_should_be_read_and_refused() {
        let root = std::env::var_os("SystemRoot").unwrap();
        let file = std::fs::File::open(std::path::Path::new(&root).join(r"System32\kernel32.dll"))
            .unwrap();

        let owner = object_owner(file.as_handle()).unwrap();

        assert_ne!(owner, current_user().unwrap());
        assert!(!is_owned_by_current_user(&owner).unwrap(), "{owner}");
    }

    #[tokio::test]
    async fn a_second_first_instance_of_an_owner_only_pipe_should_fail() {
        let name = unique_pipe("first-instance");
        let options = {
            let mut options = ServerOptions::new();
            options.first_pipe_instance(true);
            options
        };
        let _first = create_owner_only_pipe(&options, &name).unwrap();

        let second = create_owner_only_pipe(&options, &name).unwrap_err();

        assert!(
            matches!(&second, Error::Os { api: "CreateNamedPipeW", source } if source.raw_os_error() == Some(5)),
            "{second}"
        );
    }
}
