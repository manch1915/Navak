//! Conditional updates to per-user browser registrations.

use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND,
    ERROR_SUCCESS, ERROR_TRANSACTIONAL_CONFLICT, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{CommitTransaction, CreateTransaction};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyTransactedW, RegDeleteValueW, RegOpenKeyExW, RegOpenKeyTransactedW,
    RegQueryValueExW, RegSetValueExW,
};

use crate::Error;

/// The committed outcome for one key's default value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultRemoval {
    /// The value contained the exact expected REG_SZ.
    Removed,
    /// The key or default value was absent.
    Missing,
    /// A different value or type was left in place.
    KeptOther,
}

/// Removes only default REG_SZ values that exactly match the NUL-terminated manifest path.
/// Keys, named values, and files are preserved. Deletions across the given keys commit together.
///
/// # Errors
///
/// Returns an error for invalid arguments, registry access failures or a failed commit.
pub fn remove_matching_default_paths(
    keys: &[String],
    expected: &Path,
) -> Result<Vec<DefaultRemoval>, Error> {
    remove_matching_default_path_spellings(keys, expected, expected)
}

/// Removes default values that exactly match either the installation's standard path
/// or its original spelling. Both must be absolute paths. All removals commit together.
///
/// # Errors
///
/// Returns an error for invalid paths, registry access failures or a failed commit.
pub fn remove_matching_default_path_spellings(
    keys: &[String],
    expected: &Path,
    original: &Path,
) -> Result<Vec<DefaultRemoval>, Error> {
    let units = manifest_units(expected)?;
    let legacy = (original.as_os_str() != expected.as_os_str())
        .then(|| manifest_units(original))
        .transpose()?;
    let transaction = begin()?;
    let mut outcomes = Vec::with_capacity(keys.len());
    for key in keys {
        let name = registration_name(key)?;
        let mut matched = &units;
        let mut outcome = committed_default(&name, matched)?;
        if outcome == DefaultRemoval::KeptOther
            && let Some(legacy) = &legacy
        {
            matched = legacy;
            outcome = committed_default(&name, matched)?;
        }
        if outcome == DefaultRemoval::Removed {
            stage_removal(&transaction, &name, matched)?;
        }
        outcomes.push(outcome);
    }
    commit(&transaction)?;
    Ok(outcomes)
}

/// Registers all supplied default values in a single transaction. Missing values are
/// created and registrations for the exact same manifest can be installed again.
///
/// # Errors
///
/// A different existing value, invalid argument or registry failure aborts the transaction.
pub fn register_default_paths(keys: &[String], expected: &Path) -> Result<(), Error> {
    let units = manifest_units(expected)?;
    let transaction = begin()?;
    let bytes =
        u32::try_from(size_of_val(units.as_slice())).map_err(|_| Error::InvalidArgument {
            reason: "registry target path is too long",
        })?;
    for key in keys {
        let name = registration_name(key)?;
        if committed_default(&name, &units)? == DefaultRemoval::KeptOther {
            return Err(Error::from_code(
                "another browser host is already registered",
                ERROR_ALREADY_EXISTS,
            ));
        }
        let mut raw = ptr::null_mut();
        // SAFETY: name is NUL-terminated, the transaction is live, and raw receives the key.
        let status = unsafe {
            RegCreateKeyTransactedW(
                HKEY_CURRENT_USER,
                name.as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                ptr::null(),
                &raw mut raw,
                ptr::null_mut(),
                transaction.as_raw_handle(),
                ptr::null(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(Error::from_code("RegCreateKeyTransactedW", status));
        }
        let key = Key(raw);
        // SAFETY: the key is writable and bytes covers exactly the NUL-terminated path.
        let status =
            unsafe { RegSetValueExW(key.0, ptr::null(), 0, REG_SZ, units.as_ptr().cast(), bytes) };
        if status != ERROR_SUCCESS {
            return Err(Error::from_code("RegSetValueExW", status));
        }
        drop(key);
        // A change committed between our initial read and first transacted write also
        // matters. Later conflicting writes cause the transaction itself to fail.
        if committed_default(&name, &units)? == DefaultRemoval::KeptOther {
            return Err(Error::from_code(
                "registration changed during installation",
                ERROR_TRANSACTIONAL_CONFLICT,
            ));
        }
    }
    commit(&transaction)
}

fn manifest_units(expected: &Path) -> Result<Vec<u16>, Error> {
    let units: Vec<u16> = expected.as_os_str().encode_wide().chain([0]).collect();
    if !expected.is_absolute() || units[..units.len() - 1].contains(&0) {
        return Err(Error::InvalidArgument {
            reason: "expected an absolute registry target path",
        });
    }
    Ok(units)
}

fn registration_name(key: &str) -> Result<Vec<u16>, Error> {
    if !key.contains('\\') || key.split('\\').any(str::is_empty) {
        return Err(Error::InvalidArgument {
            reason: "expected a per-user registration subkey",
        });
    }
    super::wide(key)
}

fn commit(transaction: &OwnedHandle) -> Result<(), Error> {
    // SAFETY: transaction is still owned and all its keys have been closed.
    if unsafe { CommitTransaction(transaction.as_raw_handle()) } == 0 {
        return Err(Error::last_os_error("CommitTransaction"));
    }
    Ok(())
}

fn begin() -> Result<OwnedHandle, Error> {
    // SAFETY: null optional pointers select defaults and no security handle is inherited.
    let raw =
        unsafe { CreateTransaction(ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0, ptr::null()) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(Error::last_os_error("CreateTransaction"));
    }
    // SAFETY: a successful CreateTransaction gives the caller an owned CloseHandle handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns the open registry key.
        unsafe { RegCloseKey(self.0) };
    }
}

fn stage_removal(transaction: &OwnedHandle, name: &[u16], expected: &[u16]) -> Result<(), Error> {
    let mut raw = ptr::null_mut();
    // SAFETY: name is NUL-terminated, the transaction is live, and raw is writable.
    let status = unsafe {
        RegOpenKeyTransactedW(
            HKEY_CURRENT_USER,
            name.as_ptr(),
            0,
            KEY_SET_VALUE,
            &raw mut raw,
            transaction.as_raw_handle(),
            ptr::null(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(Error::from_code("RegOpenKeyTransactedW", status));
    }
    let key = Key(raw);
    // SAFETY: key belongs to the transaction; null selects only its default value.
    let status = unsafe { RegDeleteValueW(key.0, ptr::null()) };
    if status != ERROR_SUCCESS {
        return Err(Error::from_code("RegDeleteValueW", status));
    }
    // TxR does not conflict with a writer between the first read and the staged deletion.
    // Compare the committed value through an ordinary handle after staging. A later
    // conflicting write invalidates the commit.
    if committed_default(name, expected)? != DefaultRemoval::Removed {
        return Err(Error::from_code(
            "registration changed before deletion",
            ERROR_TRANSACTIONAL_CONFLICT,
        ));
    }
    Ok(())
}

fn committed_default(name: &[u16], expected: &[u16]) -> Result<DefaultRemoval, Error> {
    let mut current = ptr::null_mut();
    // SAFETY: name is NUL-terminated and current receives a separate ordinary key handle.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            name.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &raw mut current,
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(DefaultRemoval::Missing),
        ERROR_SUCCESS => {}
        other => return Err(Error::from_code("RegOpenKeyExW", other)),
    }
    let key = Key(current);
    let mut buffer = vec![0_u16; expected.len()];
    let mut bytes = u32::try_from(size_of_val(expected)).map_err(|_| Error::InvalidArgument {
        reason: "registry target path is too long",
    })?;
    let mut kind = 0;
    // SAFETY: a null name selects the default value. bytes bounds the live buffer.
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            ptr::null(),
            ptr::null(),
            &raw mut kind,
            buffer.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND => return Ok(DefaultRemoval::Missing),
        ERROR_MORE_DATA => return Ok(DefaultRemoval::KeptOther),
        ERROR_SUCCESS => {}
        other => return Err(Error::from_code("RegQueryValueExW", other)),
    }
    if kind != REG_SZ || bytes as usize != size_of_val(expected) || buffer != expected {
        return Ok(DefaultRemoval::KeptOther);
    }
    Ok(DefaultRemoval::Removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::user_env::{delete_user_key_tree, read_string_value, write_string_value};

    struct Scratch(String);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = delete_user_key_tree(&self.0);
        }
    }

    fn fixture() -> std::io::Result<(tempfile::TempDir, Scratch)> {
        let dir = tempfile::tempdir()?;
        let key = Scratch(format!(
            r"Software\NavakTest\BrowserUninstallValue-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ));
        Ok((dir, key))
    }

    #[test]
    fn an_unterminated_default_string_is_kept() -> Result<(), Box<dyn std::error::Error>> {
        use windows_sys::Win32::System::Registry::RegSetKeyValueW;
        let (dir, key) = fixture()?;
        let path = dir.path().join("shared.json");
        let name = super::super::wide(&key.0)?;
        let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
        let len = u32::try_from(size_of_val(units.as_slice()))?;
        // Win32 can accept a terminator immediately after the supplied byte count.
        units.push(0xffff);
        // SAFETY: this private fixture writes the provided bytes without appending a NUL.
        let status = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                name.as_ptr(),
                ptr::null(),
                REG_SZ,
                units.as_ptr().cast(),
                len,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        for _ in 0..2 {
            assert_eq!(
                remove_matching_default_paths(std::slice::from_ref(&key.0), &path)?,
                [DefaultRemoval::KeptOther]
            );
        }
        Ok(())
    }

    #[test]
    fn a_replacement_between_inspection_and_staging_survives()
    -> Result<(), Box<dyn std::error::Error>> {
        let (dir, key) = fixture()?;
        let path = dir.path().join("shared.json");
        let expected = super::super::wide(path.to_str().unwrap())?;
        let name = super::super::wide(&key.0)?;
        write_string_value(&key.0, "", path.to_str().unwrap(), REG_SZ)?;
        let transaction = begin()?;
        assert_eq!(
            committed_default(&name, &expected)?,
            DefaultRemoval::Removed
        );
        write_string_value(&key.0, "", "other.json", REG_SZ)?;
        assert!(stage_removal(&transaction, &name, &expected).is_err());
        drop(transaction);
        assert_eq!(
            read_string_value(&key.0, "")?,
            Some(("other.json".into(), REG_SZ))
        );
        Ok(())
    }
}
