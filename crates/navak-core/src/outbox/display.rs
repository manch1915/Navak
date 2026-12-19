use super::{ARTIFACT_PUBLISH_CLASS, OutboxEntry, OutboxLogRecord};

/// A structured preview whose keys, syntax or scalar types cannot be exposed safely.
pub const HIDDEN_OUTBOX_JSON: &str = "‹secret: hidden arguments›";

/// Project decoded JSON strings while preserving number literals, whitespace and field
/// order. A secret in syntax or a key cannot serve as an editable path into the original.
/// Invalid and duplicate-key objects have no unambiguous editable representation either.
pub fn project_outbox_json(text: &str, mask: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    use std::collections::HashSet;
    let value = serde_json::from_str::<serde_json::Value>(text).ok()?;
    if !value.is_object() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut keys = Vec::<HashSet<String>>::new();
    let mut output = String::with_capacity(text.len());
    let mut i = 0;
    let mut start = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => keys.push(HashSet::new()),
            b'}' => {
                keys.pop();
            }
            b'"' => {
                let first = i;
                i += 1;
                while bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                let token = &text[first..=i];
                let decoded: String = serde_json::from_str(token).ok()?;
                let replacement = mask(&decoded);
                if text[i + 1..].trim_start().starts_with(':') {
                    if replacement.is_some()
                        || [
                            "‹secret:",
                            "‹секрет:",
                            "[text not kept: secret masking is unavailable]",
                        ]
                        .iter()
                        .any(|marker| decoded.contains(marker))
                        || !keys.last_mut()?.insert(decoded)
                    {
                        return None;
                    }
                } else if let Some(new) = replacement {
                    output.push_str(&text[start..first]);
                    output.push_str(&serde_json::to_string(&new).ok()?);
                    start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    output.push_str(&text[start..]);
    mask(&output).is_none().then_some(output)
}

impl OutboxLogRecord {
    /// Omit a numeric account id that matches a known secret on this read.
    pub fn mask_actor_id(&mut self, mask: impl Fn(&str) -> Option<String>) {
        if self
            .telegram_user_id
            .is_some_and(|id| mask(&id.to_string()).is_some())
        {
            self.telegram_user_id = None;
        }
    }
}

impl OutboxEntry {
    /// Redact the human-readable fields of a DTO. Routing identifiers and reserved
    /// classes keep their protocol meaning, including the sealed publication classes.
    pub fn mask_card_fields(&mut self, mask: impl Fn(&str) -> Option<String>) {
        let apply = |value: &mut String| {
            if let Some(new) = mask(value) {
                *value = new;
            }
        };
        if self.mcp.is_some() || self.class == ARTIFACT_PUBLISH_CLASS {
            self.text = project_outbox_json(&self.text, &mask)
                .unwrap_or_else(|| HIDDEN_OUTBOX_JSON.to_owned());
        } else {
            apply(&mut self.text);
        }
        apply(&mut self.recipient);
        apply(&mut self.idempotency_key);
        for field in [&mut self.translation, &mut self.cwd].into_iter().flatten() {
            apply(field);
        }
        if let Some(call) = &mut self.mcp {
            apply(&mut call.server);
            apply(&mut call.tool);
        }
        if !matches!(
            self.class.as_str(),
            "git_push"
                | "pull_request"
                | "publish"
                | "deploy"
                | "message"
                | "unknown"
                | "preview_launch"
                | super::PREVIEW_LOG_CLASS
                | ARTIFACT_PUBLISH_CLASS
        ) {
            apply(&mut self.class);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_masks_project_decoded_json_without_changing_other_literals() {
        let mask = |s: &str| {
            s.contains("fixture\nvalue")
                .then(|| s.replace("fixture\nvalue", "HIDDEN"))
        };
        let doc = r#"{ "a":[{"b":"fixture\u000avalue"}], "safe":1.00e-2 }"#;
        assert_eq!(
            project_outbox_json(doc, &mask).unwrap(),
            r#"{ "a":[{"b":"HIDDEN"}], "safe":1.00e-2 }"#
        );
        for unsafe_json in [
            r#"{"fixture\nvalue":1}"#,
            r#"{"k":"fixture\nvalue""#,
            r#"{"k":1,"\u006b":2}"#,
        ] {
            assert!(project_outbox_json(unsafe_json, &mask).is_none());
        }
        let mask_number = |s: &str| s.contains("123456789").then(|| "HIDDEN".into());
        assert!(project_outbox_json(r#"{"number":123456789}"#, &mask_number).is_none());
    }
}
