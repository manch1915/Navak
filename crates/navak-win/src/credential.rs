//! Secrets kept in the Windows Credential Manager.
//!
//! Every entry is a generic credential (`CRED_TYPE_GENERIC`) persisted for the current user on
//! this machine (`CRED_PERSIST_LOCAL_MACHINE`), so it survives sign-out but does not roam to
//! other machines. Windows encrypts the stored value with the user's logon credentials.
//!
//! Target names are chosen by the caller and should be namespaced, for example
//! `Navak/mcp/<server>/<NAME>`, so [`list`] can find one group of entries by prefix. Values
//! travel as [`Secret`], which never prints its contents and wipes its buffer when dropped.

use std::ffi::OsStr;
use std::fmt;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{Ordering, compiler_fence};
use std::sync::{Mutex, PoisonError};

use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
use windows_sys::Win32::Security::Credentials::{
    CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_MAX_GENERIC_TARGET_NAME_LENGTH, CRED_PERSIST_LOCAL_MACHINE,
    CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredEnumerateW, CredFree, CredReadW, CredWriteW,
};
use windows_sys::core::BOOL;

use crate::Error;

/// Largest secret the store accepts, in bytes.
pub const MAX_SECRET_LEN: usize = CRED_MAX_CREDENTIAL_BLOB_SIZE as usize;

/// Longest target name the store accepts, in UTF-16 code units.
pub const MAX_TARGET_LEN: usize = CRED_MAX_GENERIC_TARGET_NAME_LENGTH as usize;

/// A secret value, such as an API token.
///
/// `Debug` and `Display` print a fixed redaction, so a secret that ends up in a log line or an
/// error message does not leak. The bytes are reachable only through [`Secret::expose`] and
/// [`Secret::expose_str`], which keeps every read easy to find in review. The buffer is
/// overwritten with zeros when the secret is dropped.
///
/// The type is deliberately not `Clone`: each copy would be one more buffer to wipe.
pub struct Secret {
    bytes: Vec<u8>,
}

impl Secret {
    /// Wraps raw bytes. Text should go through [`From<String>`] so it is stored as UTF-8.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// The secret's bytes. Every call site is a place where the value leaves this type.
    pub fn expose(&self) -> &[u8] {
        &self.bytes
    }

    /// The secret as text, or `None` if the stored bytes are not valid UTF-8.
    pub fn expose_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.bytes).ok()
    }

    /// Size of the secret in bytes.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

impl From<String> for Secret {
    /// Takes the string's buffer as is, so no unwiped copy of the text is left behind.
    fn from(text: String) -> Self {
        Self::new(text.into_bytes())
    }
}

impl From<Vec<u8>> for Secret {
    fn from(bytes: Vec<u8>) -> Self {
        Self::new(bytes)
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe_vec(&mut self.bytes);
    }
}

/// Stores `secret` under `target`, replacing any value already stored there.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `target` is empty, contains a NUL character or is longer
///   than [`MAX_TARGET_LEN`] UTF-16 code units.
/// - [`Error::SecretTooLarge`] if `secret` is longer than [`MAX_SECRET_LEN`] bytes; nothing is
///   written then.
/// - [`Error::Os`] if the credential store refuses the write.
pub fn write(target: &str, secret: &Secret) -> Result<(), Error> {
    let mut name = target_wide(target)?;
    let value = secret.expose();
    if value.len() > MAX_SECRET_LEN {
        return Err(Error::SecretTooLarge {
            len: value.len(),
            max: MAX_SECRET_LEN,
        });
    }
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: name.as_mut_ptr(),
        // Checked against `MAX_SECRET_LEN` above, which fits in `u32`.
        CredentialBlobSize: value.len() as u32,
        // `CredWriteW` only reads the blob; the field is `*mut` because the struct is shared
        // with `CredReadW`, which hands out memory it owns.
        CredentialBlob: value.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    let result = locked(|| {
        // SAFETY: `credential` is fully initialised; `TargetName` points to `name`, a live
        // NUL-terminated UTF-16 buffer, and `CredentialBlob` to `value`, whose length is in
        // `CredentialBlobSize`. Both outlive the call and are only read by it. All other pointer
        // fields are null, which the API accepts for a generic credential.
        unsafe { CredWriteW(&raw const credential, 0) }
    });
    result.map_err(|source| Error::Os {
        api: "CredWriteW",
        source,
    })
}

/// Replace the value witnessed at the start of an operation, while its owner is still open.
/// All writers of this conditional binding use the same per-user, per-target claim. A racing
/// update or cancellation returns false and preserves the previous binding.
///
/// # Errors
/// Propagates failures to open the claim, read, write or restore the credential.
pub fn write_if_current(
    target: &str,
    expected: Option<&Secret>,
    next: &Secret,
    open: impl Fn() -> bool,
) -> Result<bool, Error> {
    let Some(_claim) = crate::single_instance::claim_credential_write(target)? else {
        return Ok(false);
    };
    let previous = read(target)?;
    if previous.as_ref().map(Secret::expose) != expected.map(Secret::expose) || !open() {
        return Ok(false);
    }
    write(target, next)?;
    if open() {
        return Ok(true);
    }
    // The window closed during CredWriteW. No other conditional writer can pass the
    // claim until the original value is back, including when the slot was empty.
    match previous {
        Some(original) => write(target, &original)?,
        None => {
            delete(target)?;
        }
    }
    Ok(false)
}

/// The secret stored under `target`, or `None` if there is none.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `target` is not a valid target name (see [`write`]).
/// - [`Error::Os`] if the credential store fails for any reason other than a missing entry.
pub fn read(target: &str) -> Result<Option<Secret>, Error> {
    Ok(read_versioned(target)?.map(|(secret, _)| secret))
}

/// Reads a credential and its Windows `LastWritten` FILETIME from the same record.
/// The timestamp is metadata and contains no part of the secret.
///
/// # Errors
/// The same target and store errors as [`read`].
pub fn read_versioned(target: &str) -> Result<Option<(Secret, u64)>, Error> {
    let name = target_wide(target)?;
    let mut credential: *mut CREDENTIALW = ptr::null_mut();
    let result = locked(|| {
        // SAFETY: `name` is a live NUL-terminated UTF-16 buffer; `credential` is a valid place for
        // the call to store a pointer to memory it allocates, which `CredBuffer` frees below.
        unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &raw mut credential) }
    });
    if let Err(error) = result {
        if is_not_found(&error) {
            return Ok(None);
        }
        return Err(Error::Os {
            api: "CredReadW",
            source: error,
        });
    }
    let buffer = CredBuffer(credential.cast());
    // SAFETY: on success `credential` points to a valid `CREDENTIALW` that stays alive until
    // `buffer` is dropped at the end of this function.
    let credential = unsafe { &*credential };
    let written = (u64::from(credential.LastWritten.dwHighDateTime) << 32)
        | u64::from(credential.LastWritten.dwLowDateTime);
    let size = credential.CredentialBlobSize as usize;
    let blob = credential.CredentialBlob;
    if blob.is_null() || size == 0 {
        return Ok(Some((Secret::new(Vec::new()), written)));
    }
    // SAFETY: the store allocated `size` readable and writable bytes at `blob` as part of the
    // buffer that `buffer` owns; nothing else references them while this slice is alive.
    let bytes = unsafe { std::slice::from_raw_parts_mut(blob, size) };
    let secret = Secret::new(bytes.to_vec());
    // `CredFree` does not clear memory, so wipe the store's copy before handing it back.
    wipe(bytes);
    drop(buffer);
    Ok(Some((secret, written)))
}

/// Removes the entry under `target`. Returns `false` if there was none.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `target` is not a valid target name (see [`write`]).
/// - [`Error::Os`] if the credential store fails for any reason other than a missing entry.
pub fn delete(target: &str) -> Result<bool, Error> {
    let name = target_wide(target)?;
    let result = locked(|| {
        // SAFETY: `name` is a live NUL-terminated UTF-16 buffer; flags must be 0.
        unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) }
    });
    if let Err(error) = result {
        if is_not_found(&error) {
            return Ok(false);
        }
        return Err(Error::Os {
            api: "CredDeleteW",
            source: error,
        });
    }
    Ok(true)
}

/// Target names of the generic entries whose names start with `prefix`, sorted.
///
/// Only names are returned, never values. Windows compares names without regard to case.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `prefix` is empty (that would list every entry of the
///   user), contains `*` (the store's wildcard) or a NUL character, or is too long.
/// - [`Error::Os`] if the credential store fails for any reason other than finding nothing.
pub fn list(prefix: &str) -> Result<Vec<String>, Error> {
    if prefix.is_empty() {
        return Err(Error::InvalidArgument {
            reason: "credential prefix is empty",
        });
    }
    if prefix.contains('*') {
        return Err(Error::InvalidArgument {
            reason: "credential prefix contains the wildcard '*'",
        });
    }
    // The store treats a trailing `*` as "any suffix".
    let filter = target_wide(&format!("{prefix}*"))?;
    let mut count: u32 = 0;
    let mut credentials: *mut *mut CREDENTIALW = ptr::null_mut();
    let result = locked(|| {
        // SAFETY: `filter` is a live NUL-terminated UTF-16 buffer; `count` and `credentials` are
        // valid places for the call to store the result, which `CredBuffer` frees below. Flags 0
        // means the filter is applied to target names.
        unsafe { CredEnumerateW(filter.as_ptr(), 0, &raw mut count, &raw mut credentials) }
    });
    if let Err(error) = result {
        if is_not_found(&error) {
            return Ok(Vec::new());
        }
        return Err(Error::Os {
            api: "CredEnumerateW",
            source: error,
        });
    }
    let _buffer = CredBuffer(credentials.cast());
    if credentials.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: on success `credentials` points to an array of `count` pointers, each to a valid
    // `CREDENTIALW`, all inside the buffer `_buffer` keeps alive until the end of this function.
    let entries = unsafe { std::slice::from_raw_parts(credentials, count as usize) };
    let mut names = Vec::with_capacity(entries.len());
    for &entry in entries {
        if entry.is_null() {
            continue;
        }
        // SAFETY: see above; non-null entries point to valid credentials.
        let entry = unsafe { &*entry };
        if entry.Type != CRED_TYPE_GENERIC || entry.TargetName.is_null() {
            continue;
        }
        // SAFETY: `TargetName` is a non-null NUL-terminated UTF-16 string inside the buffer.
        names.push(unsafe { wide_to_string(entry.TargetName) });
    }
    names.sort();
    Ok(names)
}

/// Serialises every call into the credential store made from this process.
///
/// Measured on Windows 10 22H2: with `CredEnumerateW` and `CredReadW` running on other threads,
/// an entry that `CredDeleteW` reported as deleted was occasionally still listed afterwards
/// (about one run in fifteen of this module's parallel tests). With all calls serialised the
/// same tests left nothing behind in 70 runs. The lock covers this process only.
static STORE: Mutex<()> = Mutex::new(());

/// Runs one store call under [`STORE`] and turns its `BOOL` result into the OS error.
///
/// The thread's last error is read before the lock is released, so unlocking cannot clobber it.
fn locked(call: impl FnOnce() -> BOOL) -> Result<(), std::io::Error> {
    // The mutex guards no data, so a panic while it was held leaves nothing inconsistent.
    let _store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    if call() == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Owns a buffer allocated by a `Cred*` function and frees it with `CredFree`.
struct CredBuffer(*const core::ffi::c_void);

impl Drop for CredBuffer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer was returned by `CredReadW` or `CredEnumerateW`, is owned by
            // this guard alone and is freed exactly once, here.
            unsafe { CredFree(self.0) };
        }
    }
}

/// Reads a NUL-terminated UTF-16 string, replacing invalid code units.
///
/// # Safety
///
/// `text` must point to a readable UTF-16 string terminated by a NUL code unit.
unsafe fn wide_to_string(text: *const u16) -> String {
    let mut len = 0;
    // SAFETY: the caller guarantees a terminator, so every index up to it is readable.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` code units before the terminator were just read above.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) })
}

fn is_not_found(error: &std::io::Error) -> bool {
    // Win32 error codes are small positive values; the cast only reinterprets the type.
    error.raw_os_error() == Some(ERROR_NOT_FOUND as i32)
}

/// Validates a target name and encodes it as NUL-terminated UTF-16.
fn target_wide(target: &str) -> Result<Vec<u16>, Error> {
    if target.is_empty() {
        return Err(Error::InvalidArgument {
            reason: "credential target is empty",
        });
    }
    if target.contains('\0') {
        return Err(Error::InvalidArgument {
            reason: "credential target contains a NUL character",
        });
    }
    let mut wide: Vec<u16> = OsStr::new(target).encode_wide().collect();
    if wide.len() > MAX_TARGET_LEN {
        return Err(Error::InvalidArgument {
            reason: "credential target is longer than the store accepts",
        });
    }
    wide.push(0);
    Ok(wide)
}

/// Overwrites the vector's whole allocation, not only its length, with zeros.
fn wipe_vec(bytes: &mut Vec<u8>) {
    let len = bytes.len();
    // Bytes past `len` may hold leftovers of earlier contents, so wipe the full capacity.
    bytes.resize(bytes.capacity(), 0);
    wipe(bytes);
    bytes.truncate(len);
}

/// Overwrites `bytes` with zeros in a way the optimiser may not remove as a dead store.
fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, exclusive reference to a `u8`.
        unsafe { ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::hash::{BuildHasher, RandomState};

    use super::*;

    /// A throwaway namespace in the real credential store that is emptied when dropped, also
    /// when an assertion fails and the test unwinds.
    struct Scratch {
        prefix: String,
        targets: RefCell<Vec<String>>,
    }

    impl Scratch {
        fn new() -> Self {
            // `RandomState` is seeded from the OS random source; two draws give 128 bits.
            let a = RandomState::new().hash_one(std::process::id());
            let b = RandomState::new().hash_one(std::time::SystemTime::now());
            Self {
                prefix: format!("NavakTest/{a:016x}{b:016x}/"),
                targets: RefCell::new(Vec::new()),
            }
        }

        /// A target under this namespace, remembered so `Drop` deletes it by name.
        fn target(&self, name: &str) -> String {
            let target = format!("{}{name}", self.prefix);
            self.targets.borrow_mut().push(target.clone());
            target
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            // Delete by name first, so cleanup does not depend on enumeration succeeding.
            for target in self.targets.get_mut().drain(..) {
                let _ = delete(&target);
            }
            // Then sweep the prefix, which is unique to this value, for anything else.
            if let Ok(names) = list(&self.prefix) {
                for name in names {
                    let _ = delete(&name);
                }
            }
        }
    }

    fn text(value: &str) -> Secret {
        Secret::from(value.to_owned())
    }

    #[test]
    fn read_should_return_written_secret_when_written() {
        let scratch = Scratch::new();
        let target = scratch.target("TOKEN");

        write(&target, &text("tok-ромашка-1")).unwrap();
        let secret = read(&target).unwrap().unwrap();

        assert_eq!(secret.expose_str(), Some("tok-ромашка-1"));
    }

    #[test]
    fn read_should_return_latest_secret_when_overwritten() {
        let scratch = Scratch::new();
        let target = scratch.target("TOKEN");

        write(&target, &text("first")).unwrap();
        write(&target, &text("second")).unwrap();
        let secret = read(&target).unwrap().unwrap();

        assert_eq!(secret.expose(), b"second");
        assert_eq!(list(&scratch.prefix).unwrap(), vec![target]);
    }

    #[test]
    fn read_should_return_empty_secret_when_empty_written() {
        let scratch = Scratch::new();
        let target = scratch.target("EMPTY");

        write(&target, &Secret::new(Vec::new())).unwrap();
        let secret = read(&target).unwrap().unwrap();

        assert!(secret.is_empty());
    }

    #[test]
    fn read_should_return_none_when_missing() {
        let scratch = Scratch::new();

        let secret = read(&scratch.target("MISSING")).unwrap();

        assert!(secret.is_none());
    }

    #[test]
    fn delete_should_report_whether_entry_existed() {
        let scratch = Scratch::new();
        let target = scratch.target("TOKEN");
        write(&target, &text("value")).unwrap();

        assert!(delete(&target).unwrap());
        assert!(!delete(&target).unwrap());
        assert!(read(&target).unwrap().is_none());
    }

    #[test]
    fn list_should_return_only_entries_under_prefix() {
        let scratch = Scratch::new();
        let other = Scratch::new();
        let a = scratch.target("mcp/github/TOKEN");
        let b = scratch.target("mcp/slack/TOKEN");
        write(&a, &text("1")).unwrap();
        write(&b, &text("2")).unwrap();
        write(&other.target("mcp/github/TOKEN"), &text("3")).unwrap();

        assert_eq!(list(&scratch.prefix).unwrap(), vec![a.clone(), b]);
        assert_eq!(list(&scratch.target("mcp/github/")).unwrap(), vec![a]);
    }

    #[test]
    fn list_should_return_empty_when_nothing_matches() {
        let scratch = Scratch::new();

        assert!(list(&scratch.prefix).unwrap().is_empty());
    }

    #[test]
    fn write_should_accept_secret_when_exactly_at_limit() {
        let scratch = Scratch::new();
        let target = scratch.target("BIG");

        write(&target, &Secret::new(vec![7; MAX_SECRET_LEN])).unwrap();

        assert_eq!(read(&target).unwrap().unwrap().len(), MAX_SECRET_LEN);
    }

    #[test]
    fn write_should_fail_when_secret_too_large() {
        let scratch = Scratch::new();
        let target = scratch.target("HUGE");

        let result = write(&target, &Secret::new(vec![7; MAX_SECRET_LEN + 1]));

        assert!(matches!(
            result,
            Err(Error::SecretTooLarge { len, max }) if len == MAX_SECRET_LEN + 1 && max == MAX_SECRET_LEN
        ));
        assert!(read(&target).unwrap().is_none());
    }

    #[test]
    fn write_should_reject_target_when_empty_or_with_nul_or_too_long() {
        let long = "x".repeat(MAX_TARGET_LEN + 1);
        for target in ["", "a\0b", long.as_str()] {
            let result = write(target, &text("v"));

            assert!(matches!(result, Err(Error::InvalidArgument { .. })));
        }
    }

    #[test]
    fn list_should_reject_prefix_when_empty_or_wildcard() {
        for prefix in ["", "NavakTest/*"] {
            assert!(matches!(list(prefix), Err(Error::InvalidArgument { .. })));
        }
    }

    #[test]
    fn secret_should_redact_value_when_formatted() {
        let secret = text("hunter2-very-secret");

        let debug = format!("{secret:?}");
        let display = format!("{secret}");

        assert!(!debug.contains("hunter2"));
        assert!(!display.contains("hunter2"));
        assert!(debug.contains("REDACTED"));
    }

    #[test]
    fn wipe_vec_should_zero_whole_capacity_and_keep_length() {
        let mut bytes = Vec::with_capacity(16);
        bytes.extend_from_slice(b"secret");

        wipe_vec(&mut bytes);

        assert_eq!(bytes.len(), 6);
        // SAFETY: `wipe_vec` initialised the whole capacity with zeros.
        let all = unsafe { std::slice::from_raw_parts(bytes.as_ptr(), bytes.capacity()) };
        assert!(all.iter().all(|&b| b == 0));
    }
}
