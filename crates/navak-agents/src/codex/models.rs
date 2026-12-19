//! What a signed-in Codex offers: its models (`model/list`) and whether its
//! Windows sandbox is ready (`windowsSandbox/readiness`).

use std::time::Duration;

use navak_core::event::clip;
use navak_core::model::ModelInfo;
use serde::Deserialize;
use serde_json::{Value, json};

use super::connection::Requester;
use crate::{Error, Result};

/// Pages of `model/list` read at most; the list is short (a handful of
/// models in 0.173.0), so this only stops a server that never ends it.
const MAX_MODEL_PAGES: usize = 8;

/// Models kept at most.
const MAX_MODELS: usize = 200;

/// Bytes kept of a model's name or its display name. A longer name is not
/// one Codex would take back, so such a model is left out.
const MAX_NAME_BYTES: usize = 256;

/// Bytes kept of a model's description.
const MAX_DESCRIPTION_BYTES: usize = 1024;

/// Effort levels kept of a model, and bytes of each: together with the
/// bounds above, the whole list stays under half a megabyte however long
/// Codex's answer is.
const MAX_EFFORTS: usize = 16;
const MAX_EFFORT_BYTES: usize = 32;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsAnswer {
    #[serde(default)]
    data: Vec<ModelEntry>,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    supported_reasoning_efforts: Vec<EffortEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EffortEntry {
    reasoning_effort: String,
}

/// The models of one `model/list` answer, the default first, hidden ones
/// left out, each field cut to a bound; and the cursor of the next page.
///
/// # Errors
/// [`Error::Unsupported`] when the answer is not a list of models.
pub fn models_of(answer: Value) -> Result<(Vec<ModelInfo>, Option<String>)> {
    let answer: ModelsAnswer = serde_json::from_value(answer)
        .map_err(|_| Error::Unsupported("the answer is not a list of models"))?;
    let mut entries: Vec<ModelEntry> = answer
        .data
        .into_iter()
        .filter(|entry| !entry.hidden)
        .collect();
    // Stable: the server's order otherwise.
    entries.sort_by_key(|entry| !entry.is_default);
    let models = entries
        .into_iter()
        .filter_map(|entry| {
            let value = if entry.model.is_empty() {
                entry.id
            } else {
                entry.model
            };
            (!value.is_empty() && value.len() <= MAX_NAME_BYTES).then(|| ModelInfo {
                value,
                display_name: entry
                    .display_name
                    .filter(|name| !name.is_empty())
                    .map(|name| clip(&name, MAX_NAME_BYTES)),
                resolved_model: None,
                description: entry
                    .description
                    .filter(|text| !text.is_empty())
                    .map(|text| clip(&text, MAX_DESCRIPTION_BYTES)),
                effort_levels: entry
                    .supported_reasoning_efforts
                    .into_iter()
                    .map(|effort| effort.reasoning_effort)
                    .filter(|effort| !effort.is_empty() && effort.len() <= MAX_EFFORT_BYTES)
                    .take(MAX_EFFORTS)
                    .collect(),
            })
        })
        .collect();
    Ok((models, answer.next_cursor))
}

/// Every model the account may pick (`model/list`, all pages).
///
/// # Errors
/// As [`Requester::request`]; [`Error::Unsupported`] for an answer that is
/// not a list of models.
pub async fn list_models(requester: &Requester, timeout: Duration) -> Result<Vec<ModelInfo>> {
    let mut models = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_MODEL_PAGES {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let (page, next) = models_of(requester.request("model/list", params, timeout).await?)?;
        models.extend(page);
        models.truncate(MAX_MODELS);
        match next {
            Some(next) if models.len() < MAX_MODELS => cursor = Some(next),
            _ => break,
        }
    }
    Ok(models)
}

/// Whether Codex's Windows sandbox is set up: `ready`, `notConfigured` or
/// `updateRequired` (0.173.0), as Codex says it.
///
/// # Errors
/// As [`Requester::request`]; [`Error::Unsupported`] when the answer names
/// no status.
pub async fn sandbox_readiness(requester: &Requester, timeout: Duration) -> Result<String> {
    let answer = requester
        .request("windowsSandbox/readiness", json!({}), timeout)
        .await?;
    answer
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Error::Unsupported("the answer names no sandbox status"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_should_keep_visible_ones_with_the_default_first() {
        let answer = json!({"data": [
            {"id": "a", "model": "a", "displayName": "A", "description": "", "hidden": false,
             "isDefault": false, "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": "x"}],
             "defaultReasoningEffort": "low"},
            {"id": "h", "model": "h", "displayName": "H", "hidden": true, "isDefault": false},
            {"id": "b", "model": "b", "displayName": "B", "description": "best", "hidden": false,
             "isDefault": true, "supportedReasoningEfforts": []}
        ], "nextCursor": null});

        let (models, next) = models_of(answer).unwrap();

        let values: Vec<_> = models.iter().map(|m| m.value.as_str()).collect();
        assert_eq!(values, ["b", "a"]);
        assert_eq!(models[1].effort_levels, ["low"]);
        assert_eq!(models[1].description, None);
        assert_eq!(models[0].description.as_deref(), Some("best"));
        assert_eq!(next, None);
    }

    #[test]
    fn a_long_list_should_be_kept_within_its_bound() {
        // Every field long, on as many pages as are read: what stays is what
        // the engine caches for a day.
        let big = "d".repeat(1 << 20);
        let efforts: Vec<_> = (0..1000)
            .map(|i| json!({"reasoningEffort": format!("{i}{}", "e".repeat(100))}))
            .collect();
        let mut kept = Vec::new();
        for page in 0..MAX_MODEL_PAGES {
            let data: Vec<_> = (0..MAX_MODELS)
                .map(|i| {
                    json!({"id": format!("{page}-{i}{}", "m".repeat(5000)),
                    "displayName": big, "description": big,
                    "supportedReasoningEfforts": efforts})
                })
                .collect();
            kept.extend(models_of(json!({ "data": data })).unwrap().0);
            kept.truncate(MAX_MODELS);
        }

        let bytes: usize = kept
            .iter()
            .map(|model| {
                model.value.len()
                    + model.display_name.as_ref().map_or(0, String::len)
                    + model.description.as_ref().map_or(0, String::len)
                    + model.effort_levels.iter().map(String::len).sum::<usize>()
            })
            .sum();
        assert!(bytes <= 512 * 1024, "{bytes} bytes kept");
    }

    #[test]
    fn something_else_should_not_pass_for_a_model_list() {
        assert!(models_of(json!({"data": "no"})).is_err());
    }
}
