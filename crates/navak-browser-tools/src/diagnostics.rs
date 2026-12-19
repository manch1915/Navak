//! Mask projected diagnostic text before clipping and release it under the same owner rules.
use crate::ToolError;
use crate::markers::{MAX_OUTPUT_BYTES, wrap_page_data};
use navak_redact::{LiveRedactor, Redactor, SECRET_FIELD, is_secret_key};
use serde_json::Value;
use std::sync::Arc;
use url::Url;

const OMITTED: &str = "[body unavailable]";
const INSPECTION_BYTES: usize = 256 * 1024;

/// Credentials, queries and fragments never belong in a displayed address.
/// Check the complete path, including its decoded form, before any display truncation.
pub(crate) fn address(raw: &str, mask: &Redactor) -> String {
    if raw == "about:blank" {
        return raw.into();
    }
    let hidden = || "[address hidden]".to_owned();
    if raw.len() > 16_384 {
        return hidden();
    }
    let Ok(mut value) = Url::parse(raw) else {
        return hidden();
    };
    if !matches!(value.scheme(), "http" | "https") || !value.has_host() {
        return hidden();
    }
    let origin = value.origin().ascii_serialization();
    if !mask.find(&origin).is_empty() {
        return hidden();
    }
    if value.set_username("").is_err() || value.set_password(None).is_err() {
        return hidden();
    }
    value.set_query(None);
    value.set_fragment(None);
    let Ok(decoded) = percent_encoding::percent_decode_str(value.path()).decode_utf8() else {
        return origin;
    };
    if decoded.contains('%')
        || !mask.find(&decoded).is_empty()
        || !mask.find(value.as_str()).is_empty()
    {
        return origin;
    }
    value.into()
}

pub(crate) struct DiagnosticRead {
    live: Arc<LiveRedactor>,
    generation: u64,
    pub(crate) mask: Arc<Redactor>,
}

impl DiagnosticRead {
    pub(crate) fn begin(live: Option<&Arc<LiveRedactor>>) -> Result<Self, ToolError> {
        let live = live.ok_or(ToolError::DiagnosticsUnavailable)?.clone();
        let generation = live.known().generation();
        let mask = live.get();
        Ok(Self {
            live,
            generation,
            mask,
        })
    }

    pub(crate) fn publish(&self, content: &str) -> Result<String, ToolError> {
        let masked = if content.len() > INSPECTION_BYTES {
            "[diagnostics exceed display limit]".to_owned()
        } else {
            self.mask.redact(content).text
        };
        self.publish_masked(&masked)
    }

    pub(crate) fn publish_snapshot(&self, content: &str) -> Result<String, ToolError> {
        // The renderer masked each field and fitted complete rows. A match across
        // those fields could hide a printed reference or change row boundaries.
        if !self.mask.find(content).is_empty() {
            return Err(ToolError::DiagnosticsUnavailable);
        }
        self.publish_masked(content)
    }

    fn publish_masked(&self, content: &str) -> Result<String, ToolError> {
        let text = wrap_page_data(content, MAX_OUTPUT_BYTES);
        self.live
            .known()
            .at_generation(self.generation, |_| text)
            .ok_or(ToolError::DiagnosticsUnavailable)
    }
}

fn private_key(key: &str) -> bool {
    is_secret_key(key)
        || [
            "username",
            "email",
            "cvv",
            "cvc",
            "cc-number",
            "card_number",
        ]
        .iter()
        .any(|label| key.eq_ignore_ascii_case(label))
}

fn mask_fields(value: &mut Value, mask: &Redactor, budget: &mut usize) -> Option<bool> {
    *budget = budget.checked_sub(1)?;
    let mut changed = false;
    match value {
        Value::Object(o) => {
            for (key, value) in o {
                if !mask.find(key).is_empty() {
                    return None;
                }
                if private_key(key) {
                    *value = Value::String(mask.lang().label(SECRET_FIELD));
                    changed = true;
                } else {
                    changed |= mask_fields(value, mask, budget)?;
                }
            }
        }
        Value::Array(a) => {
            for value in a {
                changed |= mask_fields(value, mask, budget)?;
            }
        }
        Value::String(s) => {
            let safe = mask.redact(s);
            if !safe.spans.is_empty() {
                *s = safe.text;
                changed = true;
            }
        }
        _ => {}
    }
    Some(changed)
}

/// The caller provides the decoded text body. Binary bodies have a separate size-only projection.
pub(crate) fn body(raw: &str, mime: &str, mask: &Redactor, limit: usize) -> String {
    if raw.len() > INSPECTION_BYTES
        || matches!(
            mime,
            "text/html"
                | "text/xml"
                | "application/xml"
                | "application/x-www-form-urlencoded"
                | "multipart/form-data"
        )
        || raw.trim_start().starts_with('<')
    {
        return OMITTED.into();
    }
    let mut structured = None;
    if matches!(mime, "application/json" | "application/ld+json")
        || raw.trim_start().starts_with(['{', '['])
    {
        let Ok(mut json) = serde_json::from_str::<Value>(raw) else {
            return OMITTED.into();
        };
        let mut nodes_left = 4096;
        let Some(changed) = mask_fields(&mut json, mask, &mut nodes_left) else {
            return OMITTED.into();
        };
        if changed {
            structured = serde_json::to_string(&json).ok();
            if structured.is_none() {
                return OMITTED.into();
            }
        }
    }
    let out = mask.redact_truncated(structured.as_deref().unwrap_or(raw), limit);
    if out.cut {
        format!("{}\n[truncated: additional response data]", out.text)
    } else {
        out.text
    }
}
