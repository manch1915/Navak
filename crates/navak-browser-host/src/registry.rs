//! Registry values that tell each browser where the host manifest is, as plain data.
//!
//! The command line uses these keys for host diagnostics and removal. The write records
//! below describe the default values a browser reads.

use std::path::Path;

use crate::HOST_NAME;

/// Browsers the host registers with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    /// Google Chrome.
    Chrome,
    /// Microsoft Edge.
    Edge,
    /// Mozilla Firefox.
    Firefox,
}

impl Browser {
    /// Browsers registered together with the default Chromium manifest.
    pub const ALL: [Browser; 2] = [Browser::Chrome, Browser::Edge];

    /// Key under `HKEY_CURRENT_USER` that holds the manifest path.
    ///
    /// Edge also searches Chrome's key, but only reads the first manifest it finds, so each
    /// browser gets its own key pointing at the same file.
    pub fn key(self) -> String {
        let vendor = match self {
            Browser::Chrome => r"Google\Chrome",
            Browser::Edge => r"Microsoft\Edge",
            Browser::Firefox => "Mozilla",
        };
        format!(r"Software\{vendor}\NativeMessagingHosts\{HOST_NAME}")
    }
}

/// Registry hive; only the current user, so no administrator rights are needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hive {
    /// `HKEY_CURRENT_USER`.
    CurrentUser,
}

/// One string value to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryWrite {
    /// Browser this write is for.
    pub browser: Browser,
    /// Hive of the key.
    pub hive: Hive,
    /// Key path under the hive.
    pub key: String,
    /// Value name; `None` is the key's default value, which the browsers read.
    pub value_name: Option<String>,
    /// `REG_SZ` data: the full manifest path.
    pub data: String,
}

/// Writes that register the manifest at `manifest_path` with `browsers`.
///
/// The browser needs a full path in the default value, so a relative path would silently
/// break registration; callers pass [`crate::manifest::manifest_path`].
pub fn registry_writes(browsers: &[Browser], manifest_path: &Path) -> Vec<RegistryWrite> {
    let data = manifest_path.display().to_string();
    browsers
        .iter()
        .map(|&browser| RegistryWrite {
            browser,
            hive: Hive::CurrentUser,
            key: browser.key(),
            value_name: None,
            data: data.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::manifest_path;

    #[test]
    fn writes_point_chrome_and_edge_keys_at_the_manifest() {
        let path = manifest_path(Path::new(r"C:\Users\someone\AppData\Local"));
        let writes = registry_writes(&Browser::ALL, &path);
        assert_eq!(writes.len(), 2);
        assert_eq!(
            writes[0].key,
            r"Software\Google\Chrome\NativeMessagingHosts\dev.navak.browser"
        );
        assert_eq!(
            writes[1].key,
            r"Software\Microsoft\Edge\NativeMessagingHosts\dev.navak.browser"
        );
        for w in &writes {
            assert_eq!(w.hive, Hive::CurrentUser);
            assert_eq!(w.value_name, None);
            assert_eq!(
                w.data,
                r"C:\Users\someone\AppData\Local\Navak\browser\dev.navak.browser.json"
            );
        }
    }

    #[test]
    fn only_requested_browsers_are_written() {
        let writes = registry_writes(&[Browser::Edge], Path::new(r"C:\m.json"));
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].browser, Browser::Edge);
    }
}
