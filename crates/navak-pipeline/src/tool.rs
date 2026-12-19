//! The built-in MCP tool `navak/propose_reply`: its description, input schema and the check
//! of its input.
//!
//! The description is built from the pipeline's step prompts; it is how the rules reach the
//! agent in every session that has the gateway, without writing into the CLI's own files.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::InputError;
use crate::run::{Draft, Fact, OWNER_LANGUAGE, Proofread};
use crate::template::{Actor, PipelineTemplate};
use crate::text::Sensitive;

/// The server the tool is listed under on the gateway.
pub const SERVER: &str = "navak";

/// The tool name.
pub const TOOL: &str = "propose_reply";

/// A tool as the gateway lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDescription {
    /// The server name.
    pub server: &'static str,
    /// The tool name.
    pub name: &'static str,
    /// What the agent reads.
    pub description: String,
    /// JSON Schema of the input.
    pub input_schema: Value,
}

/// The description of `propose_reply` for a pipeline.
pub fn propose_reply(template: &PipelineTemplate) -> ToolDescription {
    let mut description = String::from(
        "Propose a reply to a client or recruiter. This call does not send anything: the reply \
         goes to Navak's Outbox, the owner checks the facts and approves this exact text, then \
         Navak sends it once and checks that it arrived once. Any later edit needs a new \
         approval; the same text to the same recipient is refused for a day.",
    );
    let steps: Vec<&str> = template
        .steps()
        .iter()
        .filter(|s| s.required && s.id.actor() == Actor::Agent)
        .filter_map(|s| s.prompt.as_deref())
        .collect();
    if !steps.is_empty() {
        description.push_str("\n\nBefore calling:");
        for (i, prompt) in steps.iter().enumerate() {
            description.push_str(&format!("\n{}. {prompt}", i + 1));
        }
    }
    description.push_str(
        "\n\nA call that lacks a required part is refused with the list of what to add; \
         nothing is stored then.",
    );
    ToolDescription {
        server: SERVER,
        name: TOOL,
        description,
        input_schema: input_schema(template),
    }
}

fn input_schema(template: &PipelineTemplate) -> Value {
    use crate::template::StepId;
    let mut required = vec!["channel", "recipient", "language", "text"];
    if template.requires(StepId::FactsListed) {
        required.push("facts");
    }
    if template.requires(StepId::Proofread) {
        required.push("proofread");
    }
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": {
            "channel": {
                "type": "string",
                "description": "Channel name from Navak's channel table, such as gmail or telegram."
            },
            "recipient": {
                "type": "string",
                "description": "Who gets the reply: a mail address, a chat or user id."
            },
            "thread": {
                "type": "string",
                "description": "Id of the thread or of the message being answered."
            },
            "language": {
                "type": "string",
                "description": "Language code of `text`, such as en or ru."
            },
            "text": {
                "type": "string",
                "description": "The reply in the recipient's language, exactly as it should be sent."
            },
            "translation_ru": {
                "type": "string",
                "description": format!(
                    "Russian translation of `text` for the owner. Required unless `language` is {OWNER_LANGUAGE}."
                )
            },
            "facts": {
                "type": "array",
                "description": "Every factual claim of the reply with its source.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["claim", "source"],
                    "properties": {
                        "claim": { "type": "string" },
                        "source": {
                            "type": "string",
                            "description": "A file path, a mail id or a page address."
                        }
                    }
                }
            },
            "proofread": {
                "type": "object",
                "additionalProperties": false,
                "required": ["done", "notes"],
                "properties": {
                    "done": { "type": "boolean" },
                    "notes": { "type": "string" }
                }
            }
        }
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    channel: String,
    recipient: Sensitive,
    #[serde(default)]
    thread: Option<String>,
    language: String,
    text: Sensitive,
    #[serde(default)]
    translation_ru: Option<Sensitive>,
    #[serde(default)]
    facts: Vec<FactInput>,
    #[serde(default)]
    proofread: Option<ProofreadInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FactInput {
    claim: Sensitive,
    source: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProofreadInput {
    done: bool,
    notes: Sensitive,
}

/// Turns the tool input into a draft. The shape is checked here; what the pipeline
/// requires is checked by [`crate::ReplyRun::propose`].
pub fn parse_input(input: Value) -> Result<Draft, InputError> {
    let input: Input =
        serde_json::from_value(input).map_err(|e| InputError::Malformed(safe_message(&e)))?;
    Ok(Draft {
        channel: input.channel,
        recipient: input.recipient,
        thread: input.thread,
        language: input.language,
        text: input.text,
        translation_ru: input.translation_ru.filter(|t| !t.is_blank()),
        facts: input
            .facts
            .into_iter()
            .map(|f| Fact {
                claim: f.claim,
                source: f.source,
            })
            .collect(),
        proofread: input
            .proofread
            .filter(|p| p.done)
            .map(|p| Proofread { notes: p.notes }),
    })
}

/// serde's message for a wrong type quotes the value (`invalid type: string "..."`), which
/// may be the reply itself. Only the messages that name fields are passed on.
fn safe_message(error: &serde_json::Error) -> String {
    let text = error.to_string();
    if text.starts_with("missing field") || text.starts_with("unknown field") {
        // "unknown field `x`, expected one of ..." names only field names.
        text
    } else {
        "a field has the wrong type".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_type_message_does_not_quote_the_value() {
        let err = parse_input(json!({
            "channel": "gmail",
            "recipient": "a@b.c",
            "language": "en",
            "text": "x",
            "facts": "the price is 900 EUR"
        }))
        .unwrap_err();
        let shown = err.to_string();
        assert!(!shown.contains("900"), "{shown}");
    }

    #[test]
    fn missing_and_unknown_fields_are_named() {
        let err = parse_input(json!({ "channel": "gmail" })).unwrap_err();
        assert!(err.to_string().contains("missing field"));
        let err = parse_input(json!({
            "channel": "gmail", "recipient": "a", "language": "en", "text": "x", "send_now": true
        }))
        .unwrap_err();
        assert!(err.to_string().contains("send_now"));
    }
}
