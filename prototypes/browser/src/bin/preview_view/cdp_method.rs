//! Check the installed preview's fixed commands against the browser tools' method policy.
//! History and viewport require only the agent subset. The native picker also uses owner methods.

use anyhow::{Result, ensure};
use windows::core::HSTRING;

use crate::Refused;
use crate::cdp_allowlist::{Caller, is_allowed};

pub(super) fn checked(caller: Caller, method: &'static str) -> Result<HSTRING> {
    ensure!(is_allowed(caller, method), Refused("cdp-method"));
    Ok(HSTRING::from(method))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_methods_never_reach_dispatch_and_preview_operations_are_allowed() {
        let mut sent = Vec::new();
        let mut record = |caller, method| -> Result<()> {
            sent.push(checked(caller, method)?.to_string());
            Ok(())
        };
        for method in [
            "Network.getCookies",
            "Network.getAllCookies",
            "Network.setCookie",
            "Network.setCookies",
            "Storage.getCookies",
            "Storage.setCookies",
            "Browser.getVersion",
            "Target.createTarget",
            "Page.setDownloadBehavior",
            "Runtime.evaluate",
            "DOM.disable",
            "DOM.pushNodesByBackendIdsToFrontend",
        ] {
            assert!(record(Caller::Agent, method).is_err());
            assert!(record(Caller::Owner, method).is_err());
        }
        for method in [
            "Overlay.enable",
            "Overlay.setInspectMode",
            "Overlay.disable",
        ] {
            assert!(record(Caller::Agent, method).is_err());
        }
        for method in [
            "Emulation.setDeviceMetricsOverride",
            "Emulation.clearDeviceMetricsOverride",
            "Emulation.setTouchEmulationEnabled",
            "Page.getNavigationHistory",
            "Page.navigateToHistoryEntry",
            "DOM.enable",
            "DOM.getDocument",
        ] {
            record(Caller::Agent, method).unwrap();
        }
        for method in [
            "Overlay.enable",
            "Overlay.setInspectMode",
            "Overlay.disable",
        ] {
            record(Caller::Owner, method).unwrap();
        }
        assert_eq!(sent.len(), 10);
    }
}
