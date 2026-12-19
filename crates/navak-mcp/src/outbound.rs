//! The decision point before `tools/call`: every call is classified by the outward action it
//! takes and handed to an [`OutboundGate`], which lets it through, holds it for a person to
//! confirm, or refuses it.
//!
//! The point fails closed: rules that did not load, a classifier that panicked, a gate that
//! failed, panicked or did not answer in time all refuse the call. Nothing of the call's
//! arguments reaches the gateway's logs or the messages it returns.

use std::fmt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use navak_core::mcp::ServerName;
use navak_outbox::{McpCall, McpRuleSet, McpVerdict, ToolHints};
use rmcp::model::{JsonObject, Tool};

use crate::redact::LogRedactor;

/// How long a gate may take to decide before the call is refused.
pub const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_secs(30);

/// One `tools/call` on its way to a server, with its class.
pub struct OutboundCall {
    /// The server it is for.
    pub server: ServerName,
    /// The tool, as the client named it.
    pub tool: String,
    /// The Navak session that made the call, if known.
    pub client: Option<String>,
    /// The call's arguments, to put into the Outbox entry. Never logged.
    pub arguments: Option<JsonObject>,
    /// The class and the card fields.
    pub verdict: McpVerdict,
    /// The server's setup and the tool as the server lists it now
    /// ([`held_call_fingerprint`]); none when the catalog does not list it or could not be
    /// read. An approved call is sent only to the same setup and a tool with the same
    /// fingerprint.
    pub tool_fingerprint: Option<String>,
    /// The arguments for a person to read: every string with its secrets masked by the
    /// gateway's rules and the secret values it knows. Same shape as `arguments`.
    pub shown_arguments: Option<JsonObject>,
    /// The card's recipients as `field: value`, masked the same way.
    pub shown_recipients: Vec<String>,
}

impl OutboundCall {
    /// The gateway issued this identity for a closed, local preview operation.
    /// A configured server with the same name has an external fingerprint.
    pub fn is_builtin_browser_preview(&self) -> bool {
        if self.server.as_str() != "browser"
            || !matches!(
                self.tool.as_str(),
                "browser_picked"
                    | "browser_layout"
                    | "browser_viewport"
                    | "devserver"
                    | "browser_tabs"
                    | "browser_open"
            )
        {
            return false;
        }
        let Some((epoch, schema)) = self
            .tool_fingerprint
            .as_deref()
            .and_then(|value| value.strip_prefix(crate::grant::LocalService::Browser.prefix()))
            .and_then(|tail| tail.split_once(':'))
        else {
            return false;
        };
        epoch.len() == 36
            && uuid::Uuid::parse_str(epoch).is_ok()
            && schema.len() == 16
            && schema.bytes().all(|b| b.is_ascii_hexdigit())
    }

    /// These exact calls have their own one-read owner decision. Generic Outbox
    /// replay must not receive the private log text as its persisted result.
    pub fn uses_preview_log_review(&self) -> bool {
        self.is_builtin_browser_preview()
            && self.tool == "devserver"
            && self.arguments.as_ref().is_some_and(|args| {
                serde_json::from_value::<navak_core::preview::DevserverRequest>(
                    serde_json::Value::Object(args.clone()),
                )
                .is_ok_and(|req| {
                    matches!(req, navak_core::preview::DevserverRequest::Logs { .. }) && req.valid()
                })
            })
    }

    /// True only for the gateway's engine-local artifact handler. External server and schema
    /// fingerprints use two hexadecimal hashes and cannot use this namespace.
    pub fn is_builtin_artifact(&self) -> bool {
        self.server.as_str() == "artifacts"
            && self
                .tool_fingerprint
                .as_deref()
                .is_some_and(|fp| fp.starts_with(crate::artifacts::FINGERPRINT_PREFIX))
    }
}

impl fmt::Debug for OutboundCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboundCall")
            .field("server", &self.server)
            .field("tool", &self.tool)
            .field("client", &self.client)
            .field(
                "arguments",
                &self
                    .arguments
                    .as_ref()
                    .map(|a| format!("<{} fields>", a.len())),
            )
            .field("verdict", &self.verdict)
            .field("tool_fingerprint", &self.tool_fingerprint)
            .field("shown_recipients", &self.shown_recipients.len())
            .finish_non_exhaustive()
    }
}

/// A fingerprint of a tool as a server lists it: its name and its input schema, with the
/// keys of every object in sorted order. A changed description does not change it; another
/// argument, type or required field does.
pub fn tool_fingerprint(tool: &Tool) -> String {
    let schema = serde_json::Value::Object((*tool.input_schema).clone());
    let text = format!(
        "{}\n{}",
        tool.name,
        navak_core::outbox::canonical_json(&schema)
    );
    crate::spec::fingerprint(text.as_bytes())
}

/// The fingerprint a held call carries: the server's setup ([`crate::spec::identity_hash`]:
/// its program with arguments and environment, or its address with headers) and the tool
/// ([`tool_fingerprint`]), joined by `.`. An approved call is sent only where both are
/// still the same: another program configured under the same name may take the same
/// arguments and do something else with them.
pub fn held_call_fingerprint(spec: &navak_core::mcp::ServerSpec, tool: &Tool) -> String {
    format!(
        "{}.{}",
        crate::spec::identity_hash(spec),
        tool_fingerprint(tool)
    )
}

/// `arguments` with every string masked by `redact`, the names of fields included; other
/// values as they are.
///
/// Under a field whose name says it holds a secret ([`navak_redact::is_secret_key`]: a
/// `password`, a `token`, an `api_key`), every string and number is replaced whole by a
/// label, whatever it looks like: a plain password has no shape a rule could find.
///
/// A field whose masked name another field already shows gets a number after it, so no
/// field of the call drops off the card.
pub(crate) fn mask_arguments(arguments: &JsonObject, redact: &LogRedactor) -> JsonObject {
    fn shown_key(map: &JsonObject, key: &str, redact: &LogRedactor) -> String {
        let masked = redact.redact_whole(key);
        if !map.contains_key(&masked) {
            return masked;
        }
        (2..)
            .map(|n| format!("{masked} ({n})"))
            .find(|candidate| !map.contains_key(candidate))
            .unwrap_or(masked)
    }
    fn object(source: &JsonObject, secret: bool, redact: &LogRedactor) -> JsonObject {
        let mut out = JsonObject::new();
        for (key, item) in source {
            let secret = secret || navak_redact::is_secret_key(key);
            let shown = shown_key(&out, key, redact);
            out.insert(shown, mask(item, secret, redact));
        }
        out
    }
    fn mask(value: &serde_json::Value, secret: bool, redact: &LogRedactor) -> serde_json::Value {
        match value {
            serde_json::Value::String(_) | serde_json::Value::Number(_) if secret => {
                serde_json::Value::String(secret_field_label())
            }
            serde_json::Value::String(text) => serde_json::Value::String(redact.redact_whole(text)),
            serde_json::Value::Array(items) => serde_json::Value::Array(
                items
                    .iter()
                    .map(|item| mask(item, secret, redact))
                    .collect(),
            ),
            serde_json::Value::Object(map) => {
                serde_json::Value::Object(object(map, secret, redact))
            }
            other => other.clone(),
        }
    }
    object(arguments, false, redact)
}

#[cfg(test)]
mod mask_tests {
    use super::*;

    #[test]
    fn a_known_value_used_as_a_field_name_should_be_masked_on_the_card() {
        let known = navak_redact::SharedKnown::new();
        known.add(["s3cr3t-value-of-the-owner"]);
        let redact = LogRedactor::new(known);
        let arguments: JsonObject = serde_json::from_value(serde_json::json!({
            "to": "a@example.com",
            "s3cr3t-value-of-the-owner": "x",
            "nested": {"s3cr3t-value-of-the-owner": "y"},
        }))
        .unwrap();

        let shown = serde_json::Value::Object(mask_arguments(&arguments, &redact)).to_string();

        assert!(!shown.contains("s3cr3t-value-of-the-owner"), "{shown}");
        assert!(shown.contains("a@example.com"), "{shown}");
        assert_eq!(mask_arguments(&arguments, &redact).len(), 3);
    }
}

/// The label a value under a secret field is shown as.
pub(crate) fn secret_field_label() -> String {
    navak_redact::Lang::En.label(navak_redact::SECRET_FIELD)
}

/// What a gate decided about one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    /// Run it.
    Allow,
    /// Do not run it now: it waits for a person in the Outbox. The tool gets a result saying
    /// so; `note` (an Outbox reference, for example) is added to it.
    Hold {
        /// Extra text for the agent, without the call's arguments.
        note: Option<String>,
    },
    /// Do not run it at all.
    Deny {
        /// Why, for the agent, without the call's arguments.
        reason: Option<String>,
    },
}

/// A gate could not decide. The message must not quote the call's arguments.
#[derive(Debug, thiserror::Error)]
#[error("the outbound gate failed: {0}")]
pub struct GateError(pub String);

/// The future a gate returns.
pub type GateFuture<'a> =
    Pin<Box<dyn Future<Output = std::result::Result<GateDecision, GateError>> + Send + 'a>>;

/// Decides what happens to a classified tool call before it runs.
pub trait OutboundGate: Send + Sync + 'static {
    /// Decides about one call. An error refuses the call.
    fn decide(&self, call: OutboundCall) -> GateFuture<'_>;
}

/// The gate of this step: lets every call through. The call still gets its class.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllowAll;

impl OutboundGate for AllowAll {
    fn decide(&self, _call: OutboundCall) -> GateFuture<'_> {
        Box::pin(async { Ok(GateDecision::Allow) })
    }
}

/// The decision point's settings.
#[derive(Clone)]
pub struct OutboundOptions {
    /// Whether calls go through the point at all. Off: the gateway runs every call as before.
    pub enabled: bool,
    /// Who decides.
    pub gate: Arc<dyn OutboundGate>,
    /// The owner's rules in the `navak-outbox` MCP format, added to the built-in ones.
    pub extra_rules: Option<String>,
    /// How long the gate may take.
    pub timeout: Duration,
}

impl Default for OutboundOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            gate: Arc::new(AllowAll),
            extra_rules: None,
            timeout: DEFAULT_GATE_TIMEOUT,
        }
    }
}

impl fmt::Debug for OutboundOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboundOptions")
            .field("enabled", &self.enabled)
            .field("extra_rules", &self.extra_rules.is_some())
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// The point as the gateway holds it.
pub(crate) struct Outbound {
    rules: std::result::Result<McpRuleSet, String>,
    gate: Arc<dyn OutboundGate>,
    timeout: Duration,
    redact: Arc<LogRedactor>,
}

/// What the point says about one call.
pub(crate) enum Passage {
    /// Forward it.
    Pass,
    /// Answer the tool with this text and do not forward; `held` tells a hold from a refusal.
    Stop { message: String, held: bool },
}

const NOT_RUN: &str = "It has not run.";

impl Outbound {
    /// The point for `options`, or none when it is off.
    pub(crate) fn new(options: OutboundOptions, redact: Arc<LogRedactor>) -> Option<Arc<Self>> {
        if !options.enabled {
            return None;
        }
        let rules = McpRuleSet::builtin().and_then(|rules| match &options.extra_rules {
            Some(text) => rules.with_rules(text),
            None => Ok(rules),
        });
        let rules = rules.map_err(|err| {
            tracing::warn!(error = %err, "outbound rules did not load; every tool call is refused");
            err.to_string()
        });
        Some(Arc::new(Self {
            rules,
            gate: options.gate,
            timeout: options.timeout,
            redact,
        }))
    }

    /// Classifies a call and asks the gate. `fingerprint` is the tool's as the catalog
    /// lists it ([`tool_fingerprint`]).
    pub(crate) async fn check(
        &self,
        server: &ServerName,
        tool: &str,
        arguments: Option<&JsonObject>,
        hints: ToolHints,
        client: Option<String>,
        fingerprint: Option<String>,
    ) -> Passage {
        // The tool's name is the client's text: it reaches the log masked like any other.
        let logged_tool = self.redact.redact(tool);
        let refused = |why: &str| {
            tracing::warn!(server = %server, tool = %logged_tool, why, "tool call refused before it ran");
            Passage::Stop {
                message: format!(
                    "Navak could not check this call before running it, so it refused it. {NOT_RUN}"
                ),
                held: false,
            }
        };
        let Ok(rules) = &self.rules else {
            return refused("rules did not load");
        };
        let call = McpCall {
            server: server.as_str(),
            tool,
            arguments,
            hints,
        };
        let Ok(verdict) = std::panic::catch_unwind(AssertUnwindSafe(|| rules.classify(&call)))
        else {
            return refused("classifier failed");
        };
        let class = verdict.class().name().to_owned();
        tracing::debug!(server = %server, tool = %logged_tool, class = %class, "tool call classified");
        let shown_arguments = arguments.map(|a| mask_arguments(a, &self.redact));
        let shown_recipients = verdict
            .card
            .recipients
            .iter()
            .map(|field| {
                format!(
                    "{}: {}",
                    field.field,
                    self.redact.redact_whole(&field.value)
                )
            })
            .collect();
        let call = OutboundCall {
            server: server.clone(),
            tool: tool.to_owned(),
            client,
            arguments: arguments.cloned(),
            verdict,
            tool_fingerprint: fingerprint,
            shown_arguments,
            shown_recipients,
        };
        let gate = Arc::clone(&self.gate);
        // Its own task, so a panicking gate is a refused call and not a dead session.
        let decision = tokio::spawn(async move { gate.decide(call).await });
        let decision = match tokio::time::timeout(self.timeout, decision).await {
            Ok(Ok(Ok(decision))) => decision,
            Ok(Ok(Err(err))) => {
                tracing::warn!(error = %self.redact.redact(&err.to_string()), "outbound gate failed");
                return refused("gate failed");
            }
            Ok(Err(_)) => return refused("gate panicked"),
            Err(_) => return refused("gate timed out"),
        };
        match decision {
            GateDecision::Allow => Passage::Pass,
            GateDecision::Hold { note } => Passage::Stop {
                message: with_note(
                    format!(
                        "Navak is holding this call: it acts outside on the owner's behalf \
                         ({class}) and waits for a person to confirm it in the Outbox. {NOT_RUN} \
                         Do not retry it; tell the user it is waiting for confirmation."
                    ),
                    note,
                ),
                held: true,
            },
            GateDecision::Deny { reason } => Passage::Stop {
                message: with_note(
                    format!("Navak refused this call ({class}). {NOT_RUN}"),
                    reason,
                ),
                held: false,
            },
        }
    }
}

fn with_note(message: String, note: Option<String>) -> String {
    match note {
        Some(note) if !note.trim().is_empty() => format!("{message} {note}"),
        _ => message,
    }
}

impl Outbound {
    /// Whether requests of `server` other than tool calls (reading a resource, getting a
    /// prompt, completing an argument) must be refused: the rules did not load, or the server
    /// lists a tool the classifier does not call safe. Such a server acts outside this
    /// machine, and those requests pass no check of their own, so they could carry what a
    /// held tool call would not.
    pub(crate) fn guards_reads(&self, server: &ServerName, tools: &[Tool]) -> bool {
        let Ok(rules) = &self.rules else {
            return true;
        };
        tools.iter().any(|tool| {
            let call = McpCall {
                server: server.as_str(),
                tool: &tool.name,
                arguments: None,
                hints: hints_of(tools, &tool.name),
            };
            std::panic::catch_unwind(AssertUnwindSafe(|| rules.classify(&call)))
                .map_or(true, |verdict| {
                    *verdict.class() != navak_outbox::Class::Safe
                })
        })
    }
}

/// The hints a server gives for `tool` in its catalog.
pub(crate) fn hints_of(tools: &[Tool], tool: &str) -> ToolHints {
    tools
        .iter()
        .find(|t| t.name == tool)
        .and_then(|t| t.annotations.as_ref())
        .map(|a| ToolHints {
            read_only: a.read_only_hint,
            destructive: a.destructive_hint,
            open_world: a.open_world_hint,
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod browser_provenance {
    use super::*;
    #[test]
    fn a_browser_namesake_or_an_unlisted_tool_never_gets_the_local_default() {
        let rules = McpRuleSet::builtin().unwrap();
        let server = ServerName::new("browser").unwrap();
        let tool = "browser_layout";
        let verdict = rules.classify(&McpCall {
            server: server.as_str(),
            tool,
            arguments: None,
            hints: ToolHints::default(),
        });
        let mut call = OutboundCall {
            server,
            tool: tool.to_owned(),
            client: Some("test-session".into()),
            arguments: None,
            verdict,
            tool_fingerprint: None,
            shown_arguments: None,
            shown_recipients: vec![],
        };
        let epoch = uuid::Uuid::new_v4();
        for invalid in [
            None,
            Some("0123456789abcdef.0123456789abcdef".into()),
            Some(format!("builtin:artifacts:v1:{epoch}:0123456789abcdef")),
            Some("builtin:browser:v1:invalid:0123456789abcdef".into()),
        ] {
            call.tool_fingerprint = invalid;
            assert!(!call.is_builtin_browser_preview());
        }
        call.tool_fingerprint = Some(format!("builtin:browser:v1:{epoch}:0123456789abcdef"));
        assert!(call.is_builtin_browser_preview());
        call.tool = "unsupported".into();
        assert!(!call.is_builtin_browser_preview());
        call.tool = tool.to_owned();
        call.server = ServerName::new("external").unwrap();
        assert!(!call.is_builtin_browser_preview());
    }
}
