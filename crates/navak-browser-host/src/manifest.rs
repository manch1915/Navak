//! The host manifest the browser reads, and the extension ID behind `allowed_origins`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{FIREFOX_EXTENSION_ID, HOST_NAME, extension_origin};

/// File name of the manifest; the registry value points at it.
pub fn manifest_file_name() -> String {
    format!("{HOST_NAME}.json")
}

/// Where the manifest lives: `%LOCALAPPDATA%\Navak\browser\dev.navak.browser.json`.
///
/// The folder is per user, like the `HKCU` keys that point at it, so registering needs no
/// administrator rights.
pub fn manifest_path(local_app_data: &Path) -> PathBuf {
    local_app_data
        .join("Navak")
        .join("browser")
        .join(manifest_file_name())
}

/// Native messaging manifest format used by the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Chrome and Edge share the same manifest and extension origin.
    Chromium,
    /// Firefox has its own manifest and fixed add-on ID.
    Firefox,
}

impl Family {
    /// Location registered for this browser family.
    pub fn path(self, local_app_data: &Path) -> PathBuf {
        let path = manifest_path(local_app_data);
        match self {
            Self::Chromium => path,
            Self::Firefox => path.with_file_name("dev.navak.browser.firefox.json"),
        }
    }
}

/// Firefox native messaging manifest. A Chromium origin is never accepted in its place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirefoxManifest {
    /// Name requested by the extension.
    pub name: String,
    /// Description displayed by the browser.
    pub description: String,
    /// Absolute native executable path.
    pub path: String,
    /// Native messaging transport.
    #[serde(rename = "type")]
    pub kind: String,
    /// The single Firefox add-on allowed to connect.
    pub allowed_extensions: Vec<String>,
}

impl FirefoxManifest {
    /// Builds the Firefox form using the same validated installation executable.
    pub fn for_exe(exe: &Path) -> Result<Self, ManifestError> {
        let common = HostManifest::for_exe(exe)?;
        Ok(Self {
            name: common.name,
            description: common.description,
            path: common.path,
            kind: common.kind,
            allowed_extensions: vec![FIREFOX_EXTENSION_ID.to_owned()],
        })
    }
}

/// Chrome and Edge host manifest (`type: stdio`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostManifest {
    /// Host name the extension connects to.
    pub name: String,
    /// Short description shown nowhere important.
    pub description: String,
    /// Absolute path to `navak-browser-host.exe`.
    pub path: String,
    /// Always `stdio`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Exact origins allowed to connect; no wildcards.
    pub allowed_origins: Vec<String>,
}

/// Why a manifest could not be built.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestError {
    /// The host name breaks the browser's naming rules.
    #[error("invalid host name {0:?}")]
    InvalidName(String),
    /// The host path is relative; we always write absolute paths.
    #[error("host path must be absolute: {0}")]
    RelativePath(String),
    /// The host path is not valid Unicode and cannot go into JSON.
    #[error("host path is not valid Unicode")]
    NonUnicodePath,
    /// The extension ID is not 32 letters `a`..`p`.
    #[error("invalid extension id {0:?}")]
    InvalidExtensionId(String),
    /// The `key` from the extension manifest is not valid base64.
    #[error("extension key is not valid base64")]
    InvalidKey,
}

impl HostManifest {
    /// Manifest for our host at `exe`, allowing only our extension.
    pub fn for_exe(exe: &Path) -> Result<Self, ManifestError> {
        Self::new(HOST_NAME, exe, &[extension_origin()])
    }

    /// Manifest with an explicit name and origin list, validated the way the browser does.
    pub fn new(name: &str, exe: &Path, origins: &[String]) -> Result<Self, ManifestError> {
        if !is_valid_host_name(name) {
            return Err(ManifestError::InvalidName(name.to_owned()));
        }
        if !exe.is_absolute() {
            return Err(ManifestError::RelativePath(exe.display().to_string()));
        }
        let path = exe
            .to_str()
            .ok_or(ManifestError::NonUnicodePath)?
            .to_owned();
        for origin in origins {
            let id = origin
                .strip_prefix("chrome-extension://")
                .and_then(|rest| rest.strip_suffix('/'))
                .unwrap_or_default();
            if !is_valid_extension_id(id) {
                return Err(ManifestError::InvalidExtensionId(origin.clone()));
            }
        }
        Ok(Self {
            name: name.to_owned(),
            description: "Navak browser bridge".to_owned(),
            path,
            kind: "stdio".to_owned(),
            allowed_origins: origins.to_vec(),
        })
    }

    /// Pretty JSON for the file on disk.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Browser rule: lowercase letters, digits, `_` and `.`; no leading, trailing or double dot.
pub fn is_valid_host_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
}

/// An extension ID is 32 characters from `a` to `p`.
pub fn is_valid_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// Extension ID Chrome derives from the manifest `key`: the first 16 bytes of the SHA-256
/// of the public key, each hex digit mapped `0..f` to `a..p`.
pub fn extension_id_from_key(key_base64: &str) -> Result<String, ManifestError> {
    let der = decode_base64(key_base64).ok_or(ManifestError::InvalidKey)?;
    let digest = Sha256::digest(&der);
    let mut id = String::with_capacity(32);
    for byte in &digest[..16] {
        for nibble in [byte >> 4, byte & 0x0f] {
            id.push(char::from(b'a' + nibble));
        }
    }
    Ok(id)
}

/// Standard base64 with padding; whitespace ignored. Small enough not to need a crate.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    let chunks = clean.len() / 4;
    for (i, chunk) in clean.chunks(4).enumerate() {
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && i + 1 != chunks) {
            return None;
        }
        let mut acc = 0u32;
        for &c in &chunk[..4 - pad] {
            acc = (acc << 6) | value(c)?;
        }
        acc <<= 6 * pad as u32;
        let bytes = [(acc >> 16) as u8, (acc >> 8) as u8, acc as u8];
        out.extend_from_slice(&bytes[..3 - pad]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EXTENSION_ID, PROTOCOL_VERSION};
    use serde_json::Value;

    fn extension_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extension/chromium")
    }

    fn extension_manifest() -> Value {
        let text = std::fs::read_to_string(extension_dir().join("manifest.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn base64_decodes_padding_variants() {
        assert_eq!(decode_base64("TWFu").unwrap(), b"Man");
        assert_eq!(decode_base64("TWE=").unwrap(), b"Ma");
        assert_eq!(decode_base64("TQ==").unwrap(), b"M");
        assert!(decode_base64("TQ=").is_none());
        assert!(decode_base64("T*==").is_none());
        assert!(decode_base64("TQ==TWFu").is_none());
    }

    #[test]
    fn extension_id_matches_the_key_in_the_extension_manifest() {
        let key = extension_manifest()["key"].as_str().unwrap().to_owned();
        assert_eq!(extension_id_from_key(&key).unwrap(), EXTENSION_ID);
        assert!(is_valid_extension_id(EXTENSION_ID));
    }

    #[test]
    fn extension_permissions_are_exactly_the_agreed_list() {
        let manifest = extension_manifest();
        assert_eq!(manifest["manifest_version"], 3);
        let mut perms: Vec<&str> = manifest["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        perms.sort_unstable();
        assert_eq!(
            perms,
            [
                "alarms",
                "debugger",
                "nativeMessaging",
                "storage",
                "tabGroups",
                "tabs"
            ]
        );
        // No site access and no content scripts: everything goes through chrome.debugger
        // on tabs the engine was given.
        assert!(manifest.get("host_permissions").is_none());
        assert!(manifest.get("optional_host_permissions").is_none());
        assert!(manifest.get("content_scripts").is_none());
        assert!(manifest.get("externally_connectable").is_none());
        assert!(manifest.get("web_accessible_resources").is_none());
        assert_eq!(manifest["background"]["type"], "module");
        let stop = &manifest["commands"]["stop-agent"];
        assert_eq!(stop["suggested_key"]["default"], "Ctrl+Shift+9");
        assert_eq!(stop["global"], true);
    }

    #[test]
    fn extension_protocol_and_host_name_match_the_host() {
        let text = std::fs::read_to_string(extension_dir().join("protocol.js")).unwrap();
        assert!(text.contains(&format!(
            "export const PROTOCOL_VERSION = {PROTOCOL_VERSION};"
        )));
        assert!(text.contains(&format!("export const HOST_NAME = \"{HOST_NAME}\";")));
    }

    #[test]
    fn manifest_for_exe_has_browser_fields() {
        let exe = Path::new(r"C:\Users\someone\AppData\Local\Navak\bin\navak-browser-host.exe");
        let manifest = HostManifest::for_exe(exe).unwrap();
        let json: Value = serde_json::from_str(&manifest.to_json().unwrap()).unwrap();
        assert_eq!(json["name"], HOST_NAME);
        assert_eq!(json["type"], "stdio");
        assert_eq!(json["path"], exe.to_str().unwrap());
        assert_eq!(
            json["allowed_origins"],
            serde_json::json!([format!("chrome-extension://{EXTENSION_ID}/")])
        );
        assert_eq!(json.as_object().unwrap().len(), 5);
    }

    #[test]
    fn manifest_refuses_relative_paths_bad_names_and_wildcards() {
        let exe = Path::new(r"C:\x\host.exe");
        assert!(matches!(
            HostManifest::for_exe(Path::new("host.exe")),
            Err(ManifestError::RelativePath(_))
        ));
        for name in ["Dev.navak", ".dev", "dev.", "dev..navak", "dev-navak", ""] {
            assert!(
                matches!(
                    HostManifest::new(name, exe, &[extension_origin()]),
                    Err(ManifestError::InvalidName(_))
                ),
                "{name:?}"
            );
        }
        for origin in [
            "chrome-extension://*/",
            "chrome-extension://abc/",
            "https://example.com/",
        ] {
            assert!(matches!(
                HostManifest::new(HOST_NAME, exe, &[origin.to_owned()]),
                Err(ManifestError::InvalidExtensionId(_))
            ));
        }
    }

    #[test]
    fn manifest_path_is_under_local_app_data() {
        let p = manifest_path(Path::new(r"C:\Users\someone\AppData\Local"));
        assert_eq!(
            p,
            Path::new(r"C:\Users\someone\AppData\Local\Navak\browser\dev.navak.browser.json")
        );
    }
}
