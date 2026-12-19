use super::*;
use navak_ipc::ConnectorStarted;

mod window;

const ADDRESS: &str = "https://mcp.linear.app/authorize?state=fixture";

#[test]
fn slack_app_save_and_browser_login_are_two_owner_actions() {
    let mut panel = McpPanel::new();
    panel.show(0);
    panel.open_connectors().unwrap();
    let read = panel.select_connector(Connector::Slack).unwrap();
    panel.on_answer(
        read.request,
        Ok(PanelReply::ConnectorStatus(state(
            Phase::SetupRequired,
            None,
        ))),
        1,
    );
    assert!(panel.start_connector().is_none());
    let app = navak_ipc::SlackApplication {
        client_id: SecretValue::new("app"),
        client_secret: SecretValue::new("fixture-app-secret"),
    };
    let save = panel.configure_slack(app.clone()).unwrap();
    assert!(matches!(save.op, PanelOp::ConfigureSlack(_)));
    assert!(!format!("{:?}", save.op).contains(app.client_secret.expose()));
    assert!(panel.configure_slack(app).is_none());
    panel.on_answer(
        save.request,
        Ok(PanelReply::ConnectorStatus(state(Phase::Idle, None))),
        2,
    );
    assert!(panel.requested_login_address(true).is_none());
    let start = panel.start_connector().unwrap();
    assert_eq!(start.op, PanelOp::ConnectorStart(Connector::Slack));
    let url = "https://slack.com/oauth/v2_user/authorize?state=fixture";
    panel.on_answer(start.request, started(url), 3);
    assert_eq!(panel.requested_login_address(true), Some(url));
    assert!(panel.requested_login_address(true).is_none());
    assert_eq!(
        panel.cancel_connector().unwrap().op,
        PanelOp::ConnectorCancel(Connector::Slack, "first".into())
    );
}

#[test]
fn slack_selection_rejects_linear_and_stale_sign_in_replies() {
    let mut panel = McpPanel::new();
    let stale = start(&mut panel);
    let read = panel.select_connector(Connector::Slack).unwrap();
    assert_eq!(read.op, PanelOp::ConnectorStatus(Connector::Slack));
    panel.on_answer(stale, started(ADDRESS), 2);
    assert!(panel.requested_login_address(true).is_none());
    panel.on_answer(
        read.request,
        Ok(PanelReply::ConnectorStatus(state(Phase::Idle, None))),
        3,
    );
    let start = panel.start_connector().unwrap();
    assert_eq!(start.op, PanelOp::ConnectorStart(Connector::Slack));
    panel.on_answer(start.request, started(ADDRESS), 4);
    assert!(panel.requested_login_address(true).is_none());
    let slack = SecretValue::new("https://slack.com/oauth/v2_user/authorize?state=fixture");
    assert!(trusted_address(Connector::Slack, &slack));
    assert!(!trusted_address(Connector::Linear, &slack));
}

fn state(phase: Phase, attempt: Option<&str>) -> ConnectorStatus {
    ConnectorStatus {
        phase,
        attempt: attempt.map(str::to_owned),
    }
}

fn start(panel: &mut McpPanel) -> RequestId {
    panel.show(0);
    let read = panel.open_connectors().unwrap();
    assert!(panel.start_connector().is_none());
    panel.on_answer(
        read.request,
        Ok(PanelReply::ConnectorStatus(state(Phase::Idle, None))),
        1,
    );
    let ask = panel.start_connector().unwrap();
    assert!(panel.start_connector().is_none());
    ask.request
}

fn started(address: &str) -> Result<PanelReply, ActionError> {
    Ok(PanelReply::ConnectorStarted(ConnectorStarted {
        state: state(Phase::Waiting, Some("first")),
        authorization_url: Some(SecretValue::new(address)),
    }))
}

#[test]
fn one_owner_click_opens_one_address_and_status_never_reopens_it() {
    let mut panel = McpPanel::new();
    let id = start(&mut panel);
    panel.on_answer(id, started(ADDRESS), 4);
    assert_eq!(panel.requested_login_address(true), Some(ADDRESS));
    assert_eq!(panel.requested_login_address(true), None);
    assert!(panel.poll_connector(1000).is_none());
    let read = panel.poll_connector(2010).unwrap();
    let stop = panel.cancel_connector().unwrap();
    assert_eq!(
        stop.op,
        PanelOp::ConnectorCancel(Connector::Linear, "first".into())
    );
    panel.on_answer(
        read.request,
        Ok(PanelReply::ConnectorStatus(state(
            Phase::Waiting,
            Some("first"),
        ))),
        2011,
    );
    panel.on_answer(
        stop.request,
        Ok(PanelReply::ConnectorStatus(state(
            Phase::Cancelled,
            Some("first"),
        ))),
        2012,
    );
    assert_eq!(panel.requested_login_address(true), None);
    assert!(panel.connectors.address.is_none());
    assert!(panel.poll_connector(5000).is_none());
}

#[test]
fn closing_the_drawer_while_starting_drops_a_late_browser_address() {
    let mut panel = McpPanel::new();
    let old = start(&mut panel);
    panel.close_connectors();
    let new = panel.open_connectors().unwrap();
    panel.on_answer(old, started(ADDRESS), 2);
    assert!(panel.requested_login_address(true).is_none());
    panel.on_answer(
        new.request,
        Ok(PanelReply::ConnectorStatus(state(
            Phase::Waiting,
            Some("first"),
        ))),
        3,
    );
    assert!(panel.connectors.address.is_none());
    assert!(panel.cancel_connector().is_some());
}

#[test]
fn switching_windows_preserves_a_manual_sign_in_link_without_stealing_focus() {
    let mut panel = McpPanel::new();
    let id = start(&mut panel);
    panel.on_answer(id, started(ADDRESS), 4);
    assert_eq!(panel.requested_login_address(false), None);
    assert_eq!(panel.requested_login_address(true), None);
    assert_eq!(
        panel.connectors.address.as_ref().map(SecretValue::expose),
        Some(ADDRESS)
    );
}

#[test]
fn resuming_a_saved_account_can_finish_without_a_browser() {
    let mut panel = McpPanel::new();
    panel.show(0);
    let read = panel.open_connectors().unwrap();
    panel.on_answer(
        read.request,
        Ok(PanelReply::ConnectorStatus(state(Phase::Saved, None))),
        1,
    );
    let start = panel.start_connector().unwrap();
    let ready = ConnectorStarted {
        state: state(Phase::Finishing, Some("resume")),
        authorization_url: None,
    };
    panel.on_answer(start.request, Ok(PanelReply::ConnectorStarted(ready)), 2);
    assert!(panel.requested_login_address(true).is_none());
    let read = panel.poll_connector(2100).unwrap();
    panel.on_answer(
        read.request,
        Ok(PanelReply::ConnectorStatus(state(Phase::Connected, None))),
        2101,
    );
    assert_eq!(
        panel.connectors.status.as_ref().unwrap().phase,
        Phase::Connected
    );
    assert!(panel.requested_login_address(true).is_none());
}

#[test]
fn only_the_catalog_sign_in_page_can_be_opened() {
    for address in [
        "http://mcp.linear.app/authorize",
        "https://mcp.linear.app/other",
        "https://example.org/authorize",
    ] {
        let mut panel = McpPanel::new();
        let id = start(&mut panel);
        panel.on_answer(id, started(address), 4);
        assert!(panel.requested_login_address(true).is_none());
        assert!(panel.connectors.address.is_none());
    }
}
