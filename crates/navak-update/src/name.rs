//! File names that come from the manifest.
//!
//! A name is joined to the updates folder only after it passed [`check_file_name`]: one plain
//! component of ASCII letters, digits, `-`, `_` and `.`, so no separators, drive letters,
//! `..`, NTFS streams (`:`), device names or names Windows silently trims.

/// Longest accepted name, far below `MAX_PATH` once joined to the updates folder.
const MAX_LEN: usize = 100;

/// Suffix of the file a download writes into before it is verified.
pub(crate) const PARTIAL_SUFFIX: &str = ".part";

/// Why a manifest file name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// The name is empty or longer than 100 bytes.
    #[error("file name is empty or longer than {MAX_LEN} bytes")]
    Length,
    /// The name holds something other than ASCII letters, digits, `-`, `_` and `.`.
    #[error("file name may hold only ASCII letters, digits, '-', '_' and '.'")]
    Character,
    /// The name starts or ends with a dot, or holds `..`.
    #[error("file name starts or ends with a dot or holds '..'")]
    Dots,
    /// The name is a Windows device (`CON`, `NUL`, `COM1`, ...), with or without extension.
    #[error("file name is a reserved Windows device name")]
    Device,
    /// The name ends with the suffix used for unfinished downloads.
    #[error("file name ends with the partial download suffix")]
    Partial,
}

/// Checks that `name` is safe to use as a single file name inside the updates folder.
///
/// # Errors
/// Returns the first rule the name breaks.
pub fn check_file_name(name: &str) -> Result<(), NameError> {
    if name.is_empty() || name.len() > MAX_LEN {
        return Err(NameError::Length);
    }
    if !name
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    {
        return Err(NameError::Character);
    }
    if name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return Err(NameError::Dots);
    }
    let stem = name.split('.').next().unwrap_or(name);
    if is_device(stem) {
        return Err(NameError::Device);
    }
    if name.to_ascii_lowercase().ends_with(PARTIAL_SUFFIX) {
        return Err(NameError::Partial);
    }
    Ok(())
}

fn is_device(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            let bytes = upper.as_bytes();
            bytes.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && bytes[3].is_ascii_digit()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_plain_package_names() {
        for good in [
            "Navak-0.2.0-win-x64.zip",
            "navak.exe",
            "navak_setup_0.2.0.exe",
            "a",
            "console.txt",
            "COM10.zip",
        ] {
            assert_eq!(check_file_name(good), Ok(()), "{good}");
        }
    }

    #[test]
    fn refuses_paths_devices_and_streams() {
        let cases = [
            ("", NameError::Length),
            ("..", NameError::Dots),
            ("../navak.exe", NameError::Character),
            ("..\\navak.exe", NameError::Character),
            ("sub/navak.exe", NameError::Character),
            ("C:navak.exe", NameError::Character),
            ("C:\\Windows\\navak.exe", NameError::Character),
            ("\\\\server\\share\\x.zip", NameError::Character),
            ("navak.exe:Zone.Identifier", NameError::Character),
            ("navak.exe::$DATA", NameError::Character),
            ("navak exe.zip", NameError::Character),
            ("navak.exe.", NameError::Dots),
            (".hidden", NameError::Dots),
            ("a..b", NameError::Dots),
            ("CON", NameError::Device),
            ("nul.zip", NameError::Device),
            ("Com1.exe", NameError::Device),
            ("lpt9", NameError::Device),
            ("navak.zip.part", NameError::Partial),
            ("navak.zip.PART", NameError::Partial),
            ("пакет.zip", NameError::Character),
        ];
        for (name, expected) in cases {
            assert_eq!(check_file_name(name), Err(expected), "{name}");
        }
        assert_eq!(check_file_name(&"a".repeat(101)), Err(NameError::Length));
    }
}
