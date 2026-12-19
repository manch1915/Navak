//! Read-only detection of the Evergreen WebView2 Runtime registered with Edge Update.

use std::{io, ptr};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    ERROR_UNSUPPORTED_TYPE,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_NOEXPAND, RRF_RT_REG_SZ,
    RRF_SUBKEY_WOW6432KEY, RegGetValueW,
};
use windows_sys::w;

/// Returns the registered Runtime version, checking the machine installation first.
/// Missing registrations, malformed versions and the uninstalled marker yield `None`.
///
/// # Errors
///
/// Returns the registry read error if neither location confirms an installed Runtime.
pub fn detect() -> io::Result<Option<String>> {
    detect_with(read_version)
}

fn detect_with(
    read: impl Fn(HKEY, REG_ROUTINE_FLAGS) -> io::Result<Option<String>>,
) -> io::Result<Option<String>> {
    let mut result = Ok(None);
    // Edge Update uses the 32-bit machine registry view, and the default per-user view.
    for (hive, view) in [
        (HKEY_LOCAL_MACHINE, RRF_SUBKEY_WOW6432KEY),
        (HKEY_CURRENT_USER, 0),
    ] {
        match read(hive, view) {
            Ok(Some(version)) if valid_version(&version) => return Ok(Some(version)),
            Err(error) => result = Err(error),
            Ok(_) => {}
        }
    }
    result
}

fn valid_version(version: &str) -> bool {
    let mut parts = version.split('.');
    parts.clone().count() == 4
        && parts.all(|part| {
            part.bytes().all(|byte| byte.is_ascii_digit()) && part.parse::<u32>().is_ok()
        })
        && version.bytes().any(|byte| matches!(byte, b'1'..=b'9'))
}

fn read_version(hive: HKEY, view: REG_ROUTINE_FLAGS) -> io::Result<Option<String>> {
    // Four decimal u32 components, three separators and a terminating NUL fit in one read.
    let mut buffer = [0u16; 44];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: Both names are static NUL-terminated UTF-16 strings. The predefined hive
    // remains valid and the writable buffer contains exactly the input byte count.
    let status = unsafe {
        RegGetValueW(
            hive,
            w!(r"Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"),
            w!("pv"),
            view | RRF_RT_REG_SZ | RRF_NOEXPAND,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    match status {
        ERROR_SUCCESS if bytes.is_multiple_of(2) => {
            let value = &buffer[..bytes as usize / 2];
            Ok(value
                .strip_suffix(&[0])
                .and_then(|v| String::from_utf16(v).ok()))
        }
        ERROR_SUCCESS
        | ERROR_FILE_NOT_FOUND
        | ERROR_PATH_NOT_FOUND
        | ERROR_MORE_DATA
        | ERROR_UNSUPPORTED_TYPE => Ok(None),
        other => Err(io::Error::from_raw_os_error(other as i32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Entry<'a> = Result<Option<&'a str>, io::ErrorKind>;

    fn registry(machine: Entry<'_>, user: Entry<'_>) -> io::Result<Option<String>> {
        detect_with(|hive, view| {
            let value = if hive == HKEY_LOCAL_MACHINE {
                assert_eq!(view, RRF_SUBKEY_WOW6432KEY);
                machine
            } else {
                assert_eq!(hive, HKEY_CURRENT_USER);
                assert_eq!(view, 0);
                user
            };
            Ok(value?.map(str::to_owned))
        })
    }

    #[test]
    fn missing_registrations_yield_none() -> io::Result<()> {
        assert_eq!(registry(Ok(None), Ok(None))?, None);
        Ok(())
    }

    #[test]
    fn rejects_uninstalled_and_malformed_versions() -> io::Result<()> {
        for invalid in [
            "",
            "0.0.0.0",
            "00.00.0.0",
            "false",
            "120",
            "1.2.3",
            "1.2.3.4.5",
            "1..3.4",
            "+1.2.3.4",
            "1.2.3.4 beta",
            "1.2.3.4\0ignored",
            "4294967296.0.0.0",
        ] {
            assert_eq!(registry(Ok(Some(invalid)), Ok(None))?, None, "{invalid:?}");
        }
        Ok(())
    }

    #[test]
    fn recognizes_machine_and_user_installs() -> io::Result<()> {
        let version = Some("133.0.3065.82");
        assert_eq!(registry(Ok(version), Ok(None))?.as_deref(), version);
        assert_eq!(
            registry(Ok(Some("0.0.0.0")), Ok(version))?.as_deref(),
            version
        );
        Ok(())
    }

    #[test]
    fn a_valid_version_survives_an_unreadable_location() -> io::Result<()> {
        let version = Some("0.0.0.1");
        let denied = Err(io::ErrorKind::PermissionDenied);
        assert_eq!(registry(denied, Ok(version))?.as_deref(), version);
        assert_eq!(registry(Ok(version), denied)?.as_deref(), version);
        Ok(())
    }

    #[test]
    fn reports_a_read_error_when_neither_location_confirms_installation() {
        let denied = Err(io::ErrorKind::PermissionDenied);
        for result in [
            registry(denied, Ok(None)),
            registry(Ok(Some("0.0.0.0")), denied),
        ] {
            assert!(
                matches!(result, Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
            );
        }
    }
}
