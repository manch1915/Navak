//! Stop-only native host protocol added in IPC 1.71.
use serde::{Deserialize, Serialize};

/// Native host launch family. Older hosts report no family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeBrowserFamily {
    /// This connection has no verified launch-family report.
    #[default]
    Unknown,
    /// Chrome and Edge use the same Chromium launch contract.
    Chromium,
    /// Firefox supplies its native manifest path and add-on ID.
    Firefox,
}

/// Operation exposed by an installed native port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativePortCapability {
    /// Protective Stop and its acknowledgement.
    Stop,
    /// Connection-bound offers approved in the popup and the local desktop.
    Pairing,
}

/// Features available on one live authenticated connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativePortStatus {
    /// Family established by the host's launch check.
    pub family: NativeBrowserFamily,
    /// Operations implemented by the engine's native transport.
    pub capabilities: Vec<NativePortCapability>,
}

/// Protective state observed on this native connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostStopState {
    /// A saved or newly requested stop. False never clears the latch.
    pub stopped: bool,
    /// Challenge echoed after the extension applied Stop.
    pub receipt: Option<String>,
    /// Launch family, supported from IPC 1.76.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<NativeBrowserFamily>,
}

impl HostStopState {
    /// Older receivers reject unknown fields on this method.
    #[cfg(any(windows, test))]
    pub(crate) fn for_minor(mut self, minor: u32) -> Self {
        if minor < 76 {
            self.family = None;
        }
        self
    }
}

/// The only instruction the installed host can receive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStopPoll {
    /// Challenge to forward to the extension with a stop request.
    pub stop: Option<String>,
}

/// Counts for the owner's cohort of native connections.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserStopStatus {
    /// Protective latch in this engine.
    pub stopped: bool,
    /// Number of hosts considered.
    pub hosts: usize,
    /// Hosts that acknowledged their own current challenge.
    pub confirmed: usize,
    /// Live port details for a 1.76 status query. Earlier peers return only counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<Vec<NativePortStatus>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_receivers_get_the_original_host_report_for_every_supported_minor() {
        let data = HostStopState {
            stopped: true,
            receipt: Some("fixture".into()),
            family: Some(NativeBrowserFamily::Firefox),
        };
        let legacy = serde_json::json!({"stopped":true,"receipt":"fixture"});
        for minor in 71..=75 {
            assert_eq!(
                serde_json::to_value(data.clone().for_minor(minor)).unwrap(),
                legacy
            );
        }
        assert_eq!(
            serde_json::from_value::<HostStopState>(legacy)
                .unwrap()
                .family,
            None
        );
        assert_eq!(
            serde_json::to_value(data.for_minor(76)).unwrap()["family"],
            "firefox"
        );
        assert!(
            serde_json::from_value::<HostStopState>(
                serde_json::json!({"stopped":true,"capabilities":["fixture"]})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<HostStopState>(
                serde_json::json!({"stopped":true,"family":"not-a-browser"})
            )
            .is_err()
        );
    }
}
