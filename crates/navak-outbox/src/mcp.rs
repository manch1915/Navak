//! Which outward action an MCP tool call takes, read from the server name, the tool name and
//! the arguments, before the call runs.

use std::fmt;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::mcp_rules::{MAX_NAME_LEN, normalize, strip_client_prefix};
use crate::{Class, McpRuleSet, ParseError, Part, UnknownReason, Verdict};

/// What the server says about a tool (`annotations` in `tools/list`).
///
/// These are the server's own claims and are never trusted to make a call safer: they can
/// only turn a `safe` decision into [`Class::Unknown`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolHints {
    /// `readOnlyHint`.
    #[serde(default)]
    pub read_only: Option<bool>,
    /// `destructiveHint`.
    #[serde(default)]
    pub destructive: Option<bool>,
    /// `openWorldHint`.
    #[serde(default)]
    pub open_world: Option<bool>,
}

impl ToolHints {
    /// Whether the server says the tool changes something.
    fn says_writes(self) -> bool {
        self.read_only == Some(false) || self.destructive == Some(true)
    }
}

/// One `tools/call` as the gateway sees it.
#[derive(Debug, Clone, Copy)]
pub struct McpCall<'a> {
    /// The server's name in the owner's configuration.
    pub server: &'a str,
    /// The tool name, as the client sent it.
    pub tool: &'a str,
    /// The call's arguments.
    pub arguments: Option<&'a Map<String, Value>>,
    /// The tool's annotations from the server's catalog, if known.
    pub hints: ToolHints,
}

/// One argument shown on the confirmation card.
#[derive(Clone, PartialEq, Eq)]
pub struct CardField {
    /// The argument name, as the tool calls it.
    pub field: String,
    /// The value as text; lists are joined with `, `.
    pub value: String,
}

/// What a confirmation card shows about an outgoing call: who it goes to and what it says.
///
/// The values are the owner's data: `Debug` shows only field names and lengths, so a card
/// that ends up in a log or an error does not carry them.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct OutboundCard {
    /// Addressees: `to`, `cc`, `chat_id`, `channel`, `recipient`, ..., by argument name.
    pub recipients: Vec<CardField>,
    /// `subject` or `title`.
    pub subject: Option<CardField>,
    /// `body`, `text`, `message`, ... the first one present.
    pub text: Option<CardField>,
}

impl OutboundCard {
    /// Project arguments using the same field names and ordering as the gateway.
    pub fn from_arguments(arguments: &Map<String, Value>) -> Self {
        card(Some(arguments))
    }

    /// Whether nothing was found.
    pub fn is_empty(&self) -> bool {
        self.recipients.is_empty() && self.subject.is_none() && self.text.is_none()
    }
}

impl fmt::Debug for CardField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: <{} chars>", self.field, self.value.chars().count())
    }
}

impl fmt::Debug for OutboundCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboundCard")
            .field("recipients", &self.recipients)
            .field("subject", &self.subject)
            .field("text", &self.text)
            .finish()
    }
}

/// The decision for one MCP tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpVerdict {
    /// The class, in the same shape as for a command line: one part, whose evidence is the
    /// server and tool name.
    pub verdict: Verdict,
    /// Addressee and text for the confirmation card.
    pub card: OutboundCard,
}

impl McpVerdict {
    /// The class of the call.
    pub fn class(&self) -> &Class {
        &self.verdict.class
    }
}

const RECIPIENT_FIELDS: &[&str] = &[
    "to",
    "cc",
    "bcc",
    "recipient",
    "recipients",
    "chat_id",
    "chat",
    "channel",
    "channel_id",
    "conversation_id",
    "user_id",
    "username",
    "email",
    "owner",
    "repo",
];
const SUBJECT_FIELDS: &[&str] = &["subject", "title"];
const TEXT_FIELDS: &[&str] = &["body", "text", "message", "content", "comment", "markdown"];

impl McpRuleSet {
    /// Classifies one tool call.
    ///
    /// - The strictest class of all rules that fire wins.
    /// - No rule: [`Class::Unknown`], with [`UnknownReason::WriteLikeName`] when the name has
    ///   a write word, [`UnknownReason::NotListed`] otherwise. Nothing unlisted is safe.
    /// - A `safe` decision becomes [`Class::Unknown`] when the server marks the tool as
    ///   writing ([`UnknownReason::ServerHint`]). Hints never make a call less strict.
    pub fn classify(&self, call: &McpCall<'_>) -> McpVerdict {
        let card = card(call.arguments);
        let evidence = vec![call.server.to_owned(), call.tool.to_owned()];
        if call.server.len() > MAX_NAME_LEN || call.tool.len() > MAX_NAME_LEN {
            return McpVerdict {
                verdict: single(Part {
                    class: Class::Unknown,
                    rule: None,
                    matched: Vec::new(),
                    evidence: Vec::new(),
                    via: Vec::new(),
                    reason: Some(UnknownReason::Parse(ParseError::TooLong)),
                    command: None,
                }),
                card,
            };
        }
        let fired = self.fired(call);
        let matched: Vec<String> = fired.iter().map(|&i| self.rules[i].id.clone()).collect();
        let strictest = fired.iter().map(|&i| &self.rules[i]).fold(
            None::<&crate::mcp_rules::Rule>,
            |best, rule| match best {
                Some(best) if !rule.class.is_stricter_than(&best.class) => Some(best),
                _ => Some(rule),
            },
        );
        let part = match strictest {
            None => {
                let tool = normalize(strip_client_prefix(call.tool));
                let reason = if self.has_write_word(&tool) {
                    UnknownReason::WriteLikeName
                } else {
                    UnknownReason::NotListed
                };
                Part {
                    class: Class::Unknown,
                    rule: None,
                    matched,
                    evidence,
                    via: Vec::new(),
                    reason: Some(reason),
                    command: None,
                }
            }
            Some(rule) if rule.class == Class::Safe && call.hints.says_writes() => Part {
                class: Class::Unknown,
                rule: None,
                matched,
                evidence,
                via: Vec::new(),
                reason: Some(UnknownReason::ServerHint),
                command: None,
            },
            Some(rule) => Part {
                class: rule.class.clone(),
                rule: Some(rule.id.clone()),
                matched,
                evidence,
                via: Vec::new(),
                reason: None,
                command: None,
            },
        };
        McpVerdict {
            verdict: single(part),
            card,
        }
    }
}

fn single(part: Part) -> Verdict {
    Verdict {
        class: part.class.clone(),
        parts: vec![part],
    }
}

/// Addressee, subject and text from the top-level arguments.
fn card(arguments: Option<&Map<String, Value>>) -> OutboundCard {
    let mut card = OutboundCard::default();
    let Some(arguments) = arguments else {
        return card;
    };
    // By name, whatever order the map keeps: with `serde_json/preserve_order` on anywhere in
    // the build the map holds the caller's order, and the card must not depend on it.
    let mut by_name: Vec<(&String, &Value)> = arguments.iter().collect();
    by_name.sort_by(|a, b| a.0.cmp(b.0));
    for (name, value) in by_name {
        let key = normalize(name);
        let Some(text) = as_text(value) else {
            continue;
        };
        let field = CardField {
            field: name.clone(),
            value: text,
        };
        if RECIPIENT_FIELDS.contains(&key.as_str()) {
            card.recipients.push(field);
        } else if SUBJECT_FIELDS.contains(&key.as_str()) {
            if card.subject.is_none() {
                card.subject = Some(field);
            }
        } else if TEXT_FIELDS.contains(&key.as_str()) && card.text.is_none() {
            card.text = Some(field);
        }
    }
    card
}

fn as_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn card_debug_should_hide_values() {
        let args = json!({ "to": "boss@example.com", "body": "secret plan", "subject": "hi" });
        let card = card(args.as_object());
        let shown = format!("{card:?}");
        assert!(!shown.contains("boss@example.com"));
        assert!(!shown.contains("secret plan"));
        assert!(shown.contains("to: <16 chars>"));
        assert_eq!(card.recipients[0].value, "boss@example.com");
        assert_eq!(
            card.text.as_ref().map(|f| f.value.as_str()),
            Some("secret plan")
        );
    }

    #[test]
    fn card_should_join_lists_and_skip_objects() {
        let args = json!({ "to": ["a@x.org", "b@x.org"], "chat_id": 42, "message": {"x": 1} });
        let card = card(args.as_object());
        assert_eq!(card.recipients.len(), 2);
        // Arguments come by name: `chat_id` before `to`.
        assert_eq!(card.recipients[0].value, "42");
        assert_eq!(card.recipients[1].value, "a@x.org, b@x.org");
        assert!(card.text.is_none());
    }
}
