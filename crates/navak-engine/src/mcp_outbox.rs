//! Calls of MCP tools in the outbox: the decision at the gateway, and sending an approved
//! call.
//!
//! **At the gateway** ([`McpOutboxGate`]) every `tools/call` of an agent session is decided
//! once, against the owner's tool rules and the class the gateway's classifier gave it:
//! - a rule that denies refuses it;
//! - an outward call (a message, a post, a comment, a push, ...) is held, whatever a rule
//!   allows;
//! - a rule that asks holds it: at the gateway nobody can be asked on the spot, so the
//!   person decides in the outbox;
//! - a rule that allows lets it run, and so does a call the classifier lists as safe;
//! - anything else (a server or tool the classifier does not know) is held: it never
//!   leaves without a person having seen it. A rule of the owner's that allows it lets it
//!   run from then on.
//!
//! A held call becomes an entry with the server, the tool, the session and the arguments
//! whole; the entry shows them with secrets masked, and keeps them unmasked for sending.
//! The agent reads that the call waits for confirmation. The same call repeated by the
//! agent (same session, server, tool and arguments) finds its entry instead of making a
//! second one: while the entry is open at any age, and for [`REPEAT_WINDOW_MS`] after it
//! was held whatever became of it; a call already sent is never sent again for it.
//! Anything that goes wrong on the way (the session cannot be read, the entry cannot be
//! written) refuses the call: the gateway turns an error of the gate into a refusal.
//!
//! **Sending** ([`send_approved`]): after `begin_sending`, the call is read again by the
//! classifier and must still be of the approved class; then the gateway sends exactly the
//! stored arguments once, to the same tool of the same server (its fingerprint must not
//! have changed). What came back is recorded: the server's answer with secrets masked,
//! and an id of what was sent when the answer names one (a Message-ID, the id of a message
//! or post); an error of the server; a call past its time; a call whose answer never came
//! (`outcome_unknown`: it may have gone, and only a person's retry with the confirmation
//! sends it again).
//!
//! Neither the arguments nor the server's answer reach the engine's log: only ids, the
//! server, the tool, the class and the outcome do.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use navak_core::model::{AgentKind, SessionId, Timestamp};
use navak_core::outbox::{
    MAX_OUTBOX_KEY_BYTES, MAX_OUTBOX_OUTPUT_TAIL_BYTES, MAX_OUTBOX_RECIPIENT_BYTES,
    MAX_OUTBOX_SENT_ID_BYTES, MAX_OUTBOX_TEXT_BYTES, NewOutboxEntry, OutboxCheck, OutboxEntry,
    OutboxFailure, OutboxMcpCall, OutboxState, TextSource, canonical_json,
};
use navak_mcp::{
    ApprovedCall, ApprovedError, CallToolResult, GateDecision, GateError, GateFuture, Gateway,
    OutboundCall, OutboundGate,
};
use navak_outbox::{Action, Class, Context, McpCall, McpRuleSet, Request, Subject, ToolHints};
use navak_store::{McpDedupe, Store, mcp_call_digest};
use serde_json::{Map, Value};

use crate::outbox::Outbox;
use crate::tool_rules::ToolRules;

/// How long after it was held a finished entry still answers for the same call repeated:
/// a repeat within it is told what became of the first one instead of making another.
pub(crate) const REPEAT_WINDOW_MS: Timestamp = 24 * 60 * 60 * 1000;

/// Labels the masking leaves in place of a secret, and its text when it cannot check.
const MASK_MARKS: [&str; 3] = [
    "‹secret:",
    "‹секрет:",
    "[text not kept: secret masking is unavailable]",
];

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The gate the engine puts at the gateway. Cheap to clone.
#[derive(Clone)]
pub(crate) struct McpOutboxGate {
    outbox: Outbox,
    store: Store,
    tool_rules: ToolRules,
}

impl std::fmt::Debug for McpOutboxGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpOutboxGate").finish_non_exhaustive()
    }
}

/// What the gate does with one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Allow,
    Hold,
}

impl McpOutboxGate {
    pub(crate) fn new(outbox: Outbox, store: Store, tool_rules: ToolRules) -> Self {
        Self {
            outbox,
            store,
            tool_rules,
        }
    }

    async fn decide_call(self, call: OutboundCall) -> Result<GateDecision, GateError> {
        let session = match &call.client {
            Some(client) => self.session_of(client).await?,
            None => None,
        };
        let class = call.verdict.class().clone();
        let policy = self.tool_rules.policy();
        let now = now_ms();
        let context = Context {
            agent: session.as_ref().map_or("", |s| agent_name(s.agent)),
            project: session.as_ref().map(|s| s.cwd.as_str()),
            session: session.as_ref().map(|s| s.id.0.as_str()),
            now: now / 1000,
        };
        let decision = policy.decide(&Request {
            context,
            subject: Subject::Mcp {
                call: McpCall {
                    server: call.server.as_str(),
                    tool: &call.tool,
                    arguments: call.arguments.as_ref(),
                    hints: ToolHints::default(),
                },
                class: &class,
            },
        });
        let verdict = match decision.action {
            Action::Deny => {
                if let Some(rule) = &decision.rule {
                    tracing::info!(server = %call.server, tool = %logged(self.outbox.masking(), &call.tool), rule = %rule.id, "rules: an MCP call was denied by a rule");
                }
                return Ok(GateDecision::Deny {
                    reason: Some(format!(
                        "{} Do not try to do the same another way; tell the user.",
                        decision.explain(navak_outbox::Lang::En)
                    )),
                });
            }
            // The local backend consumes one separately sealed desktop card for
            // every tail it releases. Keep private output out of generic MCP replay.
            _ if call.uses_preview_log_review() => Verdict::Allow,
            // An allowing rule never lets an outward call out without a person.
            _ if class.is_outward() => Verdict::Hold,
            Action::Ask => match (&decision.rule, &class) {
                // No rule and listed as safe: nothing goes out.
                (None, Class::Safe) => Verdict::Allow,
                (None, Class::Unknown)
                    if call.is_builtin_artifact() || call.is_builtin_browser_preview() =>
                {
                    Verdict::Allow
                }
                // A rule that asks, or a call the classifier does not know: the person
                // decides, in the outbox.
                _ => Verdict::Hold,
            },
            Action::Allow => Verdict::Allow,
        };
        if verdict == Verdict::Allow {
            return Ok(GateDecision::Allow);
        }
        let Some(session) = session else {
            tracing::warn!(server = %call.server, tool = %logged(self.outbox.masking(), &call.tool), "outbox: an MCP call without a Navak session cannot be held; refused");
            return Ok(GateDecision::Deny {
                reason: Some(
                    "Calls like this wait for the owner's confirmation, and this one does not \
                     come from a Navak session, so it cannot wait anywhere."
                        .to_owned(),
                ),
            });
        };
        self.hold(call, &class, &session.id, now).await
    }

    async fn session_of(
        &self,
        client: &str,
    ) -> Result<Option<navak_core::model::Session>, GateError> {
        let id = SessionId(client.to_owned());
        match self.store.call(move |db| db.session(&id)).await {
            Ok(session) => Ok(Some(session)),
            Err(navak_store::Error::SessionNotFound(_)) => Ok(None),
            Err(err) => {
                tracing::error!(error = %err, "outbox: the session of an MCP call could not be read; refusing");
                Err(GateError("the session could not be read".to_owned()))
            }
        }
    }

    async fn hold(
        &self,
        call: OutboundCall,
        class: &Class,
        session: &SessionId,
        now: Timestamp,
    ) -> Result<GateDecision, GateError> {
        let too_large = || {
            Ok(GateDecision::Deny {
                reason: Some(
                    "Its arguments are too large to be held for confirmation; tell the user."
                        .to_owned(),
                ),
            })
        };
        let arguments = Value::Object(call.arguments.clone().unwrap_or_default());
        let raw = arguments.to_string();
        let shown = Value::Object(call.shown_arguments.clone().unwrap_or_default());
        let text = serde_json::to_string_pretty(&shown).unwrap_or_else(|_| "{}".to_owned());
        if raw.len() > MAX_OUTBOX_TEXT_BYTES || text.len() > MAX_OUTBOX_TEXT_BYTES {
            return too_large();
        }
        let server = call.server.to_string();
        let prefix = dedupe_prefix(session, &server, &call.tool, &arguments);
        let new = NewOutboxEntry {
            session_id: session.clone(),
            class: class.name().to_owned(),
            recipient: clip(call.shown_recipients.join("; "), MAX_OUTBOX_RECIPIENT_BYTES),
            text,
            source: TextSource::Agent,
            translation: None,
            idempotency_key: format!("{prefix}:{now}"),
            cwd: None,
            created_at: now,
        };
        let held = OutboxMcpCall {
            server: server.clone(),
            tool: call.tool.clone(),
            arguments: raw,
            fingerprint: call.tool_fingerprint.clone(),
        };
        let dedupe = McpDedupe {
            prefix,
            since: now.saturating_sub(REPEAT_WINDOW_MS),
        };
        let (entry, created) = self
            .outbox
            .enqueue_mcp(new, held, dedupe)
            .await
            .map_err(|err| {
                tracing::error!(server = %server, code = ?err.code, "outbox: an MCP call could not be put in the outbox; refusing");
                GateError("the call could not be put in the outbox".to_owned())
            })?;
        tracing::info!(
            session = %session,
            entry = %entry.id,
            server = %server,
            tool = %logged(self.outbox.masking(), &call.tool),
            created,
            "outbox: an MCP call of the agent was held"
        );
        Ok(answer_for(&entry, created))
    }
}

impl OutboundGate for McpOutboxGate {
    fn decide(&self, call: OutboundCall) -> GateFuture<'_> {
        Box::pin(self.clone().decide_call(call))
    }
}

/// What the agent hears about a held call, by what became of its entry.
fn answer_for(entry: &OutboxEntry, created: bool) -> GateDecision {
    let id = &entry.id;
    if created {
        return GateDecision::Hold {
            note: Some(format!(
                "It is in the owner's outbox as entry {id}; once confirmed, Navak sends it \
                 itself. Go on with the rest of the task."
            )),
        };
    }
    let reason = match entry.state {
        OutboxState::Pending | OutboxState::Approved | OutboxState::Sending => {
            return GateDecision::Hold {
                note: Some(format!(
                    "The same call is in the owner's outbox already as entry {id}; it was \
                     not added again."
                )),
            };
        }
        OutboxState::Sent => format!(
            "The same call was confirmed and sent already (outbox entry {id}); it is not \
             sent again."
        ),
        OutboxState::Rejected => format!(
            "The owner rejected the same call (outbox entry {id}). Do not try it again; tell \
             the user."
        ),
        OutboxState::Failed => format!(
            "The same call failed when it was sent (outbox entry {id}); only the owner can \
             retry it, from the outbox."
        ),
        OutboxState::Expired | OutboxState::Other => format!(
            "The same call is in the outbox as entry {id} and no longer waits; tell the user."
        ),
    };
    GateDecision::Deny {
        reason: Some(reason),
    }
}

/// A tool's name as the log may keep it: the name is the client's text, so it is masked
/// like any other.
fn logged(masking: &crate::secrets::Masking, tool: &str) -> String {
    match masking.redactor() {
        Some(redactor) => redactor.redact(tool).text,
        None => "[not shown: secret masking is unavailable]".to_owned(),
    }
}

/// The agent's name as tool rules scope it.
fn agent_name(agent: AgentKind) -> &'static str {
    agent.as_str()
}

/// The key every entry of the same call starts with: the session and a digest of the
/// server, the tool and the arguments in canonical form. Characters a key may not hold
/// become `_`.
fn dedupe_prefix(session: &SessionId, server: &str, tool: &str, arguments: &Value) -> String {
    let digest = mcp_call_digest(server, tool, &canonical_json(arguments));
    let session: String = session
        .0
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut prefix = format!("mcp:{session}:{digest}");
    // Room for `:` and the time.
    prefix.truncate(MAX_OUTBOX_KEY_BYTES - 21);
    prefix
}

fn clip(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// Derive the destination from the displayed arguments, including after an edit
/// removes the last recipient. Mask the complete summary before clipping it.
pub(crate) fn edited_recipient(shown: &str, mask: &dyn Fn(&str) -> String) -> Option<String> {
    let args = serde_json::from_str(shown).ok()?;
    let recipients = navak_outbox::OutboundCard::from_arguments(&args).recipients;
    let summary = recipients
        .into_iter()
        .map(|field| format!("{}: {}", field.field, field.value))
        .collect::<Vec<_>>()
        .join("; ");
    Some(clip(mask(&summary), MAX_OUTBOX_RECIPIENT_BYTES))
}

/// A person's edit of the arguments of an MCP call: `edited` is the new text (a JSON
/// object), `shown` the text the entry showed, `sent` the arguments it held. Returns the
/// arguments to send and the text to show, compact and pretty.
///
/// A string left as shown keeps what it stood for, a masked secret included; a changed
/// one is sent as typed and shown through `mask`. A changed string that still carries a
/// masking label (a secret edited in place, or moved) cannot be told from what it was:
/// the edit is refused.
pub(crate) fn merge_edit(
    edited: &str,
    shown: &str,
    sent: &str,
    mask: &dyn Fn(&str) -> String,
    late_mask: &dyn Fn(&str) -> Option<String>,
) -> Result<(String, String), ()> {
    use navak_core::outbox::project_outbox_json;
    // Even deleting a masked key in the edit would silently drop its hidden original.
    for json in [shown, edited] {
        project_outbox_json(json, late_mask).ok_or(())?;
    }
    project_outbox_json(sent, &|_| None).ok_or(())?;
    let edited: Value = serde_json::from_str(edited).map_err(|_| ())?;
    let shown: Value = serde_json::from_str(shown).map_err(|_| ())?;
    let sent: Value = serde_json::from_str(sent).map_err(|_| ())?;
    if !matching_argument_paths(&shown, &sent) {
        return Err(());
    }
    let (to_send, to_show) =
        merge_value(&edited, Some(&shown), Some(&sent), mask, late_mask, false)?;
    let shown_text = serde_json::to_string_pretty(&to_show).map_err(|_| ())?;
    Ok((to_send.to_string(), shown_text))
}

/// An older or damaged view without a one-to-one path to the held arguments
/// cannot be edited by replacing the whole object. Secret numbers may be shown
/// as a string label, but a scalar never represents a hidden subtree.
fn matching_argument_paths(shown: &Value, raw: &Value) -> bool {
    match (shown, raw) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|r| matching_argument_paths(v, r)))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(v, r)| matching_argument_paths(v, r))
        }
        (Value::String(_), Value::String(_) | Value::Number(_)) => true,
        _ => shown == raw,
    }
}

/// `secret`: the value stands under a field whose name says it is a secret
/// ([`navak_redact::is_secret_key`]); whatever it looks like, it is shown as a label.
fn merge_value(
    edited: &Value,
    shown: Option<&Value>,
    sent: Option<&Value>,
    mask: &dyn Fn(&str) -> String,
    late_mask: &dyn Fn(&str) -> Option<String>,
    secret: bool,
) -> Result<(Value, Value), ()> {
    let secret_label = || Value::String(navak_redact::Lang::En.label(navak_redact::SECRET_FIELD));
    match edited {
        Value::String(text) => {
            if let (Some(Value::String(was)), Some(original)) = (shown, sent)
                && (was == text || late_mask(was).as_deref() == Some(text.as_str()))
            {
                return Ok((
                    original.clone(),
                    Value::String(late_mask(was).unwrap_or_else(|| was.clone())),
                ));
            }
            if MASK_MARKS.iter().any(|mark| text.contains(mark)) {
                return Err(());
            }
            if secret {
                return Ok((Value::String(text.clone()), secret_label()));
            }
            Ok((Value::String(text.clone()), Value::String(mask(text))))
        }
        Value::Number(_) if secret => Ok((edited.clone(), secret_label())),
        Value::Object(map) => {
            let mut send = Map::new();
            let mut show = Map::new();
            for (key, value) in map {
                // A field name the card shows masked cannot be told back into the one sent:
                // such a call is approved or rejected as it is, never edited.
                if MASK_MARKS.iter().any(|mark| key.contains(mark)) || mask(key) != *key {
                    return Err(());
                }
                let (a, b) = merge_value(
                    value,
                    shown.and_then(|s| s.get(key)),
                    sent.and_then(|s| s.get(key)),
                    mask,
                    late_mask,
                    secret || navak_redact::is_secret_key(key),
                )?;
                send.insert(key.clone(), a);
                show.insert(key.clone(), b);
            }
            Ok((Value::Object(send), Value::Object(show)))
        }
        Value::Array(items) => {
            let mut send = Vec::with_capacity(items.len());
            let mut show = Vec::with_capacity(items.len());
            for (index, value) in items.iter().enumerate() {
                let (a, b) = merge_value(
                    value,
                    shown.and_then(|s| s.get(index)),
                    sent.and_then(|s| s.get(index)),
                    mask,
                    late_mask,
                    secret,
                )?;
                send.push(a);
                show.push(b);
            }
            Ok((Value::Array(send), Value::Array(show)))
        }
        other => Ok((other.clone(), other.clone())),
    }
}

// ----- sending -----

/// The future of [`McpSend::call_approved`].
pub(crate) type SendFuture<'a> =
    Pin<Box<dyn Future<Output = Result<CallToolResult, ApprovedError>> + Send + 'a>>;

/// What the sender needs of the gateway.
pub(crate) trait McpSend: Send + Sync {
    /// Sends one approved call ([`Gateway::call_approved`]).
    fn call_approved(&self, call: ApprovedCall) -> SendFuture<'_>;
    /// `text` with its secrets masked ([`Gateway::mask_text`]).
    fn mask(&self, text: &str) -> String;
}

impl McpSend for Gateway {
    fn call_approved(&self, call: ApprovedCall) -> SendFuture<'_> {
        Box::pin(Gateway::call_approved(self, call))
    }

    fn mask(&self, text: &str) -> String {
        self.mask_text(text)
    }
}

/// What came of sending one approved call.
#[derive(Debug)]
pub(crate) struct McpOutcome {
    pub(crate) failure: Option<OutboxFailure>,
    /// The server's answer or error, masked, at most the tail limit.
    pub(crate) output_tail: String,
    pub(crate) output_cut: bool,
    pub(crate) check: OutboxCheck,
    pub(crate) sent_id: Option<String>,
}

impl McpOutcome {
    fn failed(failure: OutboxFailure) -> Self {
        Self {
            failure: Some(failure),
            output_tail: String::new(),
            output_cut: false,
            check: OutboxCheck::NotChecked,
            sent_id: None,
        }
    }
}

/// Sends one approved call; see the module's documentation. `entry` is the entry as
/// `begin_sending` left it.
pub(crate) async fn send_approved(
    entry: &OutboxEntry,
    call: OutboxMcpCall,
    rules: Option<&McpRuleSet>,
    mcp: Option<&Arc<dyn McpSend>>,
    timeout: Duration,
) -> McpOutcome {
    let arguments = match serde_json::from_str::<Value>(&call.arguments) {
        Ok(Value::Object(arguments)) => arguments,
        // Not what was held: nothing is sent.
        _ => return McpOutcome::failed(OutboxFailure::ClassChanged),
    };
    let Some(rules) = rules else {
        return McpOutcome::failed(OutboxFailure::ClassChanged);
    };
    let verdict = rules.classify(&McpCall {
        server: &call.server,
        tool: &call.tool,
        arguments: Some(&arguments),
        hints: ToolHints::default(),
    });
    if !still_the_approved_class(verdict.class(), &entry.class) {
        return McpOutcome::failed(OutboxFailure::ClassChanged);
    }
    let Some(mcp) = mcp else {
        return McpOutcome::failed(OutboxFailure::ServerUnavailable);
    };
    let Ok(server) = navak_core::mcp::ServerName::new(&call.server) else {
        return McpOutcome::failed(OutboxFailure::ToolChanged);
    };
    let answer = mcp
        .call_approved(ApprovedCall {
            server,
            tool: call.tool.clone(),
            arguments: Some(arguments),
            fingerprint: call.fingerprint.clone(),
            timeout,
        })
        .await;
    match answer {
        Ok(result) => outcome_of(&result, mcp.as_ref()),
        Err(ApprovedError::ToolChanged(why)) => {
            // Which of the server's setup and the tool changed, for the person.
            let mut outcome = McpOutcome::failed(OutboxFailure::ToolChanged);
            outcome.output_tail = why.to_owned();
            outcome
        }
        Err(ApprovedError::NotSent(why)) => {
            let mut outcome = McpOutcome::failed(OutboxFailure::ServerUnavailable);
            (outcome.output_tail, outcome.output_cut) = tail(&mcp.mask(&why));
            outcome
        }
        Err(ApprovedError::TimedOut) => McpOutcome::failed(OutboxFailure::TimedOut),
        Err(ApprovedError::OutcomeUnknown(why)) => {
            let mut outcome = McpOutcome::failed(OutboxFailure::OutcomeUnknown);
            (outcome.output_tail, outcome.output_cut) = tail(&mcp.mask(&why));
            outcome
        }
        Err(ApprovedError::Server { code, message }) => {
            let mut outcome = McpOutcome::failed(OutboxFailure::SendFailed);
            (outcome.output_tail, outcome.output_cut) =
                tail(&mcp.mask(&format!("error {code}: {message}")));
            outcome
        }
    }
}

/// Whether the call read again is still what was approved: the same class, or, for a
/// call held as unknown, one the classifier now lists as safe.
fn still_the_approved_class(class: &Class, approved: &str) -> bool {
    class.name() == approved || (approved == Class::Unknown.name() && *class == Class::Safe)
}

/// The record of a tool's answer: success or the tool's own error, its text masked, and
/// the id of what was sent when the answer names one.
fn outcome_of(result: &CallToolResult, mcp: &dyn McpSend) -> McpOutcome {
    let value = serde_json::to_value(result).unwrap_or(Value::Null);
    let is_error = value
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut texts: Vec<String> = value
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let structured = value.get("structuredContent").filter(|v| !v.is_null());
    if let Some(structured) = structured {
        texts.push(structured.to_string());
    }
    let (output_tail, output_cut) = tail(&mcp.mask(&texts.join("\n")));
    let sent_id = if is_error {
        None
    } else {
        structured
            .and_then(id_in)
            .or_else(|| {
                texts.iter().find_map(|text| {
                    serde_json::from_str::<Value>(text)
                        .ok()
                        .and_then(|v| id_in(&v))
                })
            })
            .map(|id| clip(mcp.mask(&id), MAX_OUTBOX_SENT_ID_BYTES))
    };
    McpOutcome {
        failure: is_error.then_some(OutboxFailure::SendFailed),
        output_tail,
        output_cut,
        check: if sent_id.is_some() {
            OutboxCheck::ServerId
        } else {
            OutboxCheck::ToolResult
        },
        sent_id,
    }
}

/// Fields a server names what it sent with, most telling first.
const ID_FIELDS: [&str; 12] = [
    "message_id",
    "messageId",
    "Message-ID",
    "message-id",
    "id",
    "ts",
    "post_id",
    "comment_id",
    "thread_id",
    "html_url",
    "permalink",
    "url",
];
/// Objects an answer may wrap what it sent in.
const ID_WRAPPERS: [&str; 5] = ["message", "result", "data", "item", "post"];

/// The id of what was sent, in an answer that is a JSON object: at its top, or one level
/// down in a usual wrapper.
fn id_in(value: &Value) -> Option<String> {
    let at = |object: &Value| {
        ID_FIELDS.iter().find_map(|field| match object.get(field)? {
            Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
    };
    if !value.is_object() {
        return None;
    }
    at(value).or_else(|| {
        ID_WRAPPERS
            .iter()
            .find_map(|wrapper| value.get(wrapper).filter(|v| v.is_object()).and_then(at))
    })
}

/// The end of `text`, at most the tail limit, and whether anything was left out.
fn tail(text: &str) -> (String, bool) {
    if text.len() <= MAX_OUTBOX_OUTPUT_TAIL_BYTES {
        return (text.to_owned(), false);
    }
    let mut start = text.len() - MAX_OUTBOX_OUTPUT_TAIL_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (text[start..].to_owned(), true)
}

#[cfg(test)]
mod tests;
