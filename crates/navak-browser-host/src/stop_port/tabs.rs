//! Fixed tab-ownership messages on a confirmed native connection.
use navak_ipc::{BrowserPairState, BrowserTabCommand, BrowserTabReport};
use serde_json::Value;

pub(super) struct TabLink {
    enabled: bool,
    sent: Option<(String, String)>,
}

impl TabLink {
    pub(super) fn new(pairing: bool, minor: u32, hello: &Value) -> Self {
        let enabled = pairing
            && minor >= navak_ipc::BROWSER_TABS_MINOR
            && hello["capabilities"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.as_str() == Some("native_tabs_v1"))
            });
        Self {
            enabled,
            sent: None,
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn report(
        &self,
        frame: &Value,
        state: Option<&BrowserPairState>,
        stopped: bool,
    ) -> Option<BrowserTabReport> {
        let Some(BrowserPairState::Paired { grant }) = state else {
            return None;
        };
        if !self.enabled
            || stopped
            || frame["type"] != "native_tab_report"
            || frame.as_object()?.len() != 2
        {
            return None;
        }
        let report: BrowserTabReport = serde_json::from_value(frame.get("report")?.clone()).ok()?;
        (report.grant == *grant && report.valid()).then_some(report)
    }

    pub(super) fn command<'a>(
        &mut self,
        command: Option<&'a BrowserTabCommand>,
        state: Option<&BrowserPairState>,
        stopped: bool,
    ) -> Option<&'a BrowserTabCommand> {
        let Some(BrowserPairState::Paired { grant }) = state else {
            self.sent = None;
            return None;
        };
        let command = command?;
        if !self.enabled
            || stopped
            || command.grant != *grant
            || !command.valid()
            || self
                .sent
                .as_ref()
                .is_some_and(|(g, d)| g == grant && d == &command.delivery)
        {
            return None;
        }
        self.sent = Some((grant.clone(), command.delivery.clone()));
        Some(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_ipc::BrowserTabAction;
    use serde_json::json;

    const G: &str = "11111111-1111-4111-8111-111111111111";
    const D: &str = "22222222-2222-4222-8222-222222222222";
    const GROUP: &str = "33333333-3333-4333-8333-333333333333";

    #[test]
    fn tabs_need_pairing_the_new_engine_and_an_opted_in_extension() {
        let hello = json!({"capabilities":["native_tabs_v1"]});
        assert!(TabLink::new(true, 82, &hello).enabled());
        assert!(!TabLink::new(false, 82, &hello).enabled());
        assert!(!TabLink::new(true, 81, &hello).enabled());
        assert!(!TabLink::new(true, 82, &json!({"capabilities":[]})).enabled());
    }

    #[test]
    fn ownership_frames_require_the_current_grant_and_carry_no_page_data() {
        let mut link = TabLink::new(true, 82, &json!({"capabilities":["native_tabs_v1"]}));
        let state = BrowserPairState::Paired { grant: G.into() };
        let mut cmd = BrowserTabCommand {
            grant: G.into(),
            delivery: D.into(),
            group: GROUP.into(),
            action: BrowserTabAction::OpenBlank {
                label: "session-01".into(),
            },
        };
        assert!(link.command(Some(&cmd), Some(&state), true).is_none());
        assert!(link.command(Some(&cmd), Some(&state), false).is_some());
        assert!(link.command(Some(&cmd), Some(&state), false).is_none());
        cmd.grant = GROUP.into();
        assert!(link.command(Some(&cmd), Some(&state), false).is_none());
        let frame = json!({"type":"native_tab_report","report":{"grant":G,"event":{"kind":"opened","delivery":D,"tab":41}}});
        assert!(link.report(&frame, Some(&state), false).is_some());
        assert!(link.report(&frame, Some(&state), true).is_none());
        assert!(
            link.report(&frame, Some(&BrowserPairState::Available), false)
                .is_none()
        );
        let mut foreign = frame.clone();
        foreign["report"]["grant"] = json!(GROUP);
        assert!(link.report(&foreign, Some(&state), false).is_none());
        let mut private = frame;
        private["report"]["event"]["url"] = json!("https://example.test/private");
        assert!(link.report(&private, Some(&state), false).is_none());
    }
}
