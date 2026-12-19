//! Owner-only Telegram settings (protocol 1.45).

use super::mcp::SecretValue;
use navak_core::provider::ProviderId;
use serde::{Deserialize, Serialize};

/// API destination and speech model explicitly selected in the owner's window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramVoiceRoute {
    /// Version of the provider account shown when the destination was chosen.
    pub key_version: String,
    /// The saved custom provider whose key may be used.
    pub provider: ProviderId,
    /// Provider revision displayed with the address.
    pub revision: u64,
    /// The address to which the owner agreed to send audio.
    pub base_url: String,
    /// The speech model selected by the owner.
    pub model: String,
}

/// A local settings action. Secrets are redacted from formatted calls and replies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum TelegramSettings {
    /// Read current state.
    Status,
    /// Replace the token in Windows Credential Manager and start this bot.
    SetToken {
        /// New token; never returned.
        token: SecretValue,
    },
    /// Turn polling on or off.
    SetEnabled {
        /// Requested setting.
        enabled: bool,
    },
    /// Issue a one-time pairing code.
    IssueCode,
    /// Link the candidate explicitly chosen in the local window.
    Confirm {
        /// Candidate's Telegram account id.
        user_id: i64,
    },
    /// Reject the candidate and invalidate the code.
    Reject,
    /// Revoke the existing link.
    Unlink,
    /// Allow this linked account to send voice to a chosen provider, or switch it off.
    SetVoice {
        /// Local grant observed by this window.
        link_id: String,
        /// The linked account shown by the window.
        user_id: i64,
        /// Absent when switching off.
        route: Option<TelegramVoiceRoute>,
    },
}

/// Pairing state visible only to a local owner connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TelegramPairing {
    /// No active pairing.
    Unlinked,
    /// A code was issued.
    Waiting,
    /// A private account matched a code; no account is linked yet.
    Candidate {
        /// The account waiting to be linked.
        user_id: i64,
        /// Display name supplied by Telegram.
        name: String,
        /// Public username, if supplied.
        username: Option<String>,
    },
    /// The linked user's id.
    Linked {
        /// Authorized private account.
        user_id: i64,
    },
}

/// Result of a settings action. Only the call that issued a code receives it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramStatus {
    /// Identity of the active private link, for local settings changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_link: Option<String>,
    /// The private chat's configured speech destination, absent by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<TelegramVoiceRoute>,
    /// Polling was enabled locally.
    pub enabled: bool,
    /// A token exists in the credential store.
    pub has_token: bool,
    /// Authenticated and polling now.
    pub running: bool,
    /// Count of dropped untrusted updates in this service run.
    pub ignored: u64,
    /// Current authorized account or pairing state.
    pub pairing: TelegramPairing,
    /// Newly issued code, redacted when printed.
    pub code: Option<SecretValue>,
    /// A link containing this code, redacted when printed.
    pub link: Option<SecretValue>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_credential_and_outgoing_pairing_link_have_redacted_debug() {
        let marker = "fixture-secret-marker";
        let call = crate::Call::TelegramSettings(TelegramSettings::SetToken {
            token: SecretValue::new(marker),
        });
        let status = TelegramStatus {
            voice_link: None,
            voice: None,
            enabled: true,
            has_token: true,
            running: true,
            ignored: 0,
            pairing: TelegramPairing::Waiting,
            code: Some(SecretValue::new(marker)),
            link: Some(SecretValue::new(format!(
                "https://t.me/test?start={marker}"
            ))),
        };
        let reply = crate::Reply::Telegram(Box::new(status));
        assert!(reply.fits(&call));
        assert!(!format!("{call:?} {reply:?}").contains(marker));
    }
}
