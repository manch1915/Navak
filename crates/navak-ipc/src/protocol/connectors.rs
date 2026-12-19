//! Owner window controls for the built-in connector catalog, protocol 1.61.

use serde::{Deserialize, Serialize};

/// A fixed catalog entry selected by the owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Connector {
    /// Native public client with dynamic registration.
    #[default]
    Linear,
    /// Requires a separately configured Slack application.
    Slack,
}

/// Select a catalog entry without supplying any endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorRef {
    /// Catalog entry.
    pub connector: Connector,
}

/// Registered Slack application supplied by the owner. Both fields are redacted in diagnostics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlackApplication {
    /// Registered client ID.
    pub client_id: crate::SecretValue,
    /// Secret for the pinned Slack token endpoint.
    pub client_secret: crate::SecretValue,
}

/// Cancel the displayed attempt without affecting a later login.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorCancel {
    /// Catalog entry.
    pub connector: Connector,
    /// Opaque attempt identifier returned by the engine.
    pub attempt: String,
}

/// Non-sensitive state suitable for a status panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorPhase {
    /// Ready to connect.
    Idle,
    /// Checking metadata and the public registration.
    Preparing,
    /// The engine awaits the external browser.
    Waiting,
    /// A verified grant is being committed.
    Finishing,
    /// The gateway holds a usable bearer for the selected server.
    Connected,
    /// A refresh credential is saved. The registered desktop can resume it with start.
    Saved,
    /// A fresh browser login is required to obtain usable access.
    LoginRequired,
    /// The owner declined authorization.
    Denied,
    /// The attempt was cancelled or its desktop disconnected.
    Cancelled,
    /// The attempt expired.
    Expired,
    /// An endpoint, local commit or gateway installation failed.
    Failed,
    /// The provider needs an application configuration.
    SetupRequired,
}

/// The state of a catalog entry, without its authorization URL or credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorStatus {
    /// The current state.
    pub phase: ConnectorPhase,
    /// Identifier of the current or most recent attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<String>,
}

/// Only the initiating desktop receives the URL to open on explicit user action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorStarted {
    /// State after preparing the selected entry.
    pub state: ConnectorStatus,
    /// Sensitive because the authorization URL carries the pending state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_url: Option<crate::SecretValue>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_application_has_no_endpoint_override_or_diagnostic_credential() {
        let app =
            serde_json::json!({"client_id":"fixture-client","client_secret":"fixture-secret"});
        let parsed: SlackApplication = serde_json::from_value(app.clone()).unwrap();
        let debug = format!("{:?}", crate::Call::ConfigureSlack(parsed));
        assert!(!debug.contains("fixture-"));
        for key in [
            "token_endpoint",
            "issuer",
            "resource",
            "scope",
            "redirect_uri",
        ] {
            let mut extra = app.clone();
            extra[key] = "override".into();
            assert!(serde_json::from_value::<SlackApplication>(extra).is_err());
        }
    }

    #[test]
    fn only_start_carries_the_sensitive_browser_address() {
        let state = ConnectorStatus {
            phase: ConnectorPhase::Waiting,
            attempt: Some("attempt".into()),
        };
        let started = ConnectorStarted {
            state: state.clone(),
            authorization_url: Some(crate::SecretValue::new("sensitive-fixture")),
        };
        assert!(
            serde_json::to_string(&started)
                .unwrap()
                .contains("sensitive-fixture")
        );
        assert!(!format!("{started:?}").contains("sensitive-fixture"));
        assert_eq!(
            serde_json::to_value(state).unwrap(),
            serde_json::json!({"phase":"waiting","attempt":"attempt"})
        );
        assert!(
            serde_json::from_value::<ConnectorRef>(
                serde_json::json!({"connector":"linear", "url":"https://other.test"})
            )
            .is_err()
        );
    }
}
