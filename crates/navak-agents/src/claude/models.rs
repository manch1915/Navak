//! The models Claude Code offers and their effort levels.
//!
//! The CLI lists them itself: the answer to the `initialize` control request
//! carries `models`, each with `value`, `displayName`, `resolvedModel`,
//! `description`, `supportsEffort` and `supportedEffortLevels` (seen with
//! CLI 2.1.302; the Agent SDK's `Query.supportedModels()` returns the same
//! `ModelInfo`). [`ask_cli`] starts a short-lived process that sends nothing
//! but that request, so it costs no tokens. [`BUILT_IN`] is the fallback
//! when the CLI cannot be asked.

use std::time::Duration;

use navak_core::model::ModelInfo;
use serde::Deserialize;

use super::session::{ClaudeSession, SpawnOptions};
use crate::Result;

/// Effort levels every current Claude model takes, as the CLI listed them.
const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// The aliases CLI 2.1.302 listed on 03.12.2026, without the dated ids: what
/// a client shows when the CLI cannot be asked.
pub const BUILT_IN: &[(&str, &str)] = &[
    ("default", "Default (recommended)"),
    ("opus", "Opus"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
    ("fable", "Fable"),
];

/// [`BUILT_IN`] as [`ModelInfo`]s.
pub fn built_in() -> Vec<ModelInfo> {
    BUILT_IN
        .iter()
        .map(|(value, name)| ModelInfo {
            value: (*value).to_owned(),
            display_name: Some((*name).to_owned()),
            resolved_model: None,
            description: None,
            effort_levels: EFFORTS.iter().map(|e| (*e).to_owned()).collect(),
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wire {
    value: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    resolved_model: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    supports_effort: bool,
    #[serde(default)]
    supported_effort_levels: Vec<String>,
}

/// Longest field kept from the CLI's answer, in characters.
const MAX_FIELD_CHARS: usize = 200;

/// Most models kept from one answer.
const MAX_MODELS: usize = 100;

fn cut(text: String) -> String {
    if text.chars().count() <= MAX_FIELD_CHARS {
        text
    } else {
        text.chars().take(MAX_FIELD_CHARS).collect()
    }
}

/// The models in an `initialize` answer; entries that do not parse are
/// skipped. `None` when the answer has no `models` list at all.
pub fn from_initialize(answer: &serde_json::Value) -> Option<Vec<ModelInfo>> {
    let list = answer.get("models")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|entry| serde_json::from_value::<Wire>(entry.clone()).ok())
            .filter(|wire| !wire.value.is_empty())
            .take(MAX_MODELS)
            .map(|wire| ModelInfo {
                value: cut(wire.value),
                display_name: wire.display_name.map(cut),
                resolved_model: wire.resolved_model.map(cut),
                description: wire.description.map(cut),
                effort_levels: if wire.supports_effort {
                    wire.supported_effort_levels.into_iter().map(cut).collect()
                } else {
                    Vec::new()
                },
            })
            .collect(),
    )
}

/// Asks the CLI for its models: starts it with `options` (no message is
/// sent), sends `initialize`, reads the list and closes it again.
///
/// # Errors
/// When the process cannot start, does not answer within `timeout`, or
/// answers without a list ([`crate::Error::Control`]).
pub async fn ask_cli(options: &SpawnOptions, timeout: Duration) -> Result<Vec<ModelInfo>> {
    let (session, events) = ClaudeSession::spawn(options).await?;
    // Nothing is read from the stream; dropping it keeps the reader draining.
    drop(events);
    let answer = session.initialize(timeout).await;
    let _ = session.shutdown_with_grace(Duration::from_secs(2)).await;
    from_initialize(&answer?)
        .ok_or_else(|| crate::Error::Control("the answer lists no models".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cli_list_should_keep_effort_levels_only_for_models_that_take_them() {
        // Two entries as CLI 2.1.302 answered `initialize`.
        let answer = serde_json::json!({"models": [
            {"value": "haiku", "resolvedModel": "claude-haiku-5-5", "displayName": "Haiku 5.5",
             "description": "Fastest for quick answers", "supportsEffort": true,
             "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"],
             "supportsAdaptiveThinking": true},
            {"value": "claude-haiku-4-5-20251001", "displayName": "Haiku 4.5",
             "supportsThinkingOff": true},
            {"no": "value"}
        ]});

        let models = from_initialize(&answer).unwrap();

        let summary: Vec<_> = models
            .iter()
            .map(|m| {
                (
                    m.value.as_str(),
                    m.resolved_model.as_deref(),
                    m.effort_levels.len(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("haiku", Some("claude-haiku-5-5"), 5),
                ("claude-haiku-4-5-20251001", None, 0)
            ]
        );
        assert_eq!(from_initialize(&serde_json::json!({"commands": []})), None);
    }
}
