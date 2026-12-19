//! Which engine methods a remote client may call, as data.
//!
//! The list is closed: a method that is not on it is refused, so a method added to the
//! protocol later stays local until someone adds it here on purpose. The method name is
//! checked first and the parameters are not read at all for a refused method; only a few
//! methods on the list have their parameters looked at, to refuse the parts that only the
//! machine may do ("allow always", remembered rules, an edited command, approving an
//! outbox entry of high or unknown risk).
//!
//! Never remote, by design: secrets and the MCP gateway (`mcp.*`), providers and keys,
//! settings, rules, schedules, permission modes (`sessions.configure`), terminals, files,
//! git, the hook (`hook.check`), and stopping or updating the engine.

use serde_json::Value;

use crate::device::{Scope, Scopes};
use crate::error::Forbidden;
use crate::risk::{OutboxRisks, Risk, UnknownOutboxRisks};

/// What is checked in a method's parameters beyond the method name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamCheck {
    /// Nothing; the engine's own parsing applies.
    None,
    /// `requests.answer`: only `allow_once` or `deny`; no remembered rule or suggestion,
    /// no edited tool input.
    AnswerOnceOrDeny,
    /// `sessions.send`: no attachments (a remote client cannot upload them).
    NoAttachments,
    /// `outbox.decide`: `reject` always; `approve` only for an entry the engine reports as
    /// [`Risk::Low`]. A high-risk entry, or one whose risk is unknown, is approved only in
    /// the window.
    OutboxLowRiskApproval,
}

/// One allowed method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodRule {
    /// The method name on the wire.
    pub method: &'static str,
    /// The scope it needs; `None` for the handshake, which every paired device makes.
    pub scope: Option<Scope>,
    /// What is checked in its parameters.
    pub params: ParamCheck,
}

const fn rule(method: &'static str, scope: Scope) -> MethodRule {
    MethodRule {
        method,
        scope: Some(scope),
        params: ParamCheck::None,
    }
}

/// Every method a remote client may call. Anything else is refused.
pub const REMOTE_METHODS: &[MethodRule] = &[
    MethodRule {
        method: "hello",
        scope: None,
        params: ParamCheck::None,
    },
    // Read: sessions, the feed, the queue, open requests and the outbox.
    rule("sessions.list", Scope::Read),
    rule("sessions.get", Scope::Read),
    rule("sessions.summaries", Scope::Read),
    rule("sessions.transcript", Scope::Read),
    rule("summaries.subscribe", Scope::Read),
    rule("summaries.unsubscribe", Scope::Read),
    rule("events.subscribe", Scope::Read),
    rule("events.unsubscribe", Scope::Read),
    rule("events.resume", Scope::Read),
    rule("queue.list", Scope::Read),
    rule("requests.list", Scope::Read),
    rule("outbox.list", Scope::Read),
    rule("outbox.get", Scope::Read),
    // Send: a message into a session, and the queue of waiting messages.
    MethodRule {
        method: "sessions.send",
        scope: Some(Scope::Send),
        params: ParamCheck::NoAttachments,
    },
    rule("queue.edit", Scope::Send),
    rule("queue.move", Scope::Send),
    rule("queue.cancel", Scope::Send),
    // Approve: "allow once" or "deny" on a permission request; reject any outbox entry,
    // approve only a low-risk one. Both go through the same queue the window uses.
    MethodRule {
        method: "requests.answer",
        scope: Some(Scope::Approve),
        params: ParamCheck::AnswerOnceOrDeny,
    },
    MethodRule {
        method: "outbox.decide",
        scope: Some(Scope::Approve),
        params: ParamCheck::OutboxLowRiskApproval,
    },
];

/// The rule for `method`, if it is allowed at all.
pub fn rule_for(method: &str) -> Option<&'static MethodRule> {
    REMOTE_METHODS.iter().find(|r| r.method == method)
}

/// Whether a device with `scopes` may call `method` with `raw_params` (the JSON text of
/// the call's `params`, or `None` when absent).
///
/// The method name is checked before anything else: for a method off the list the
/// parameters are never parsed, so a malformed or hostile body cannot reach a parser.
///
/// No outbox is consulted here, so every outbox approval is refused; the gate calls
/// [`authorize_with`] with the engine's [`OutboxRisks`].
pub fn authorize(scopes: &Scopes, method: &str, raw_params: Option<&str>) -> Result<(), Forbidden> {
    authorize_with(scopes, method, raw_params, &UnknownOutboxRisks)
}

/// [`authorize`], reading the risk of outbox entries from `risks`.
pub fn authorize_with(
    scopes: &Scopes,
    method: &str,
    raw_params: Option<&str>,
    risks: &dyn OutboxRisks,
) -> Result<(), Forbidden> {
    let Some(rule) = rule_for(method) else {
        return Err(Forbidden::Method(method.to_owned()));
    };
    if let Some(scope) = rule.scope
        && !scopes.contains(scope)
    {
        return Err(Forbidden::Scope {
            method: method.to_owned(),
            scope: scope.as_str(),
        });
    }
    check_params(rule, raw_params, risks)
}

fn check_params(
    rule: &MethodRule,
    raw: Option<&str>,
    risks: &dyn OutboxRisks,
) -> Result<(), Forbidden> {
    if rule.params == ParamCheck::None {
        return Ok(());
    }
    let refuse = |reason: &'static str| Forbidden::Params {
        method: rule.method.to_owned(),
        reason,
    };
    // A checked method with unreadable parameters is refused here rather than passed on:
    // the engine might read them differently than this check did.
    let value: Value = match raw {
        Some(text) => serde_json::from_str(text).map_err(|_| refuse("parameters are not JSON"))?,
        None => Value::Null,
    };
    let Value::Object(map) = value else {
        return Err(refuse("parameters must be an object"));
    };
    let absent = |key: &str| map.get(key).is_none_or(Value::is_null);
    match rule.params {
        ParamCheck::None => Ok(()),
        ParamCheck::AnswerOnceOrDeny => {
            match map.get("decision").and_then(Value::as_str) {
                Some("allow_once" | "deny") => {}
                _ => {
                    return Err(refuse(
                        "only \"allow once\" or \"deny\" from a remote device",
                    ));
                }
            }
            if !absent("remember") || !absent("suggestion") {
                return Err(refuse(
                    "remembered answers and rules are made on the machine",
                ));
            }
            if !absent("updated_input") {
                return Err(refuse("an edited command is approved on the machine"));
            }
            Ok(())
        }
        ParamCheck::NoAttachments => match map.get("attachments") {
            None | Some(Value::Null) => Ok(()),
            Some(Value::Array(a)) if a.is_empty() => Ok(()),
            Some(_) => Err(refuse("attachments are not accepted from a remote device")),
        },
        ParamCheck::OutboxLowRiskApproval => {
            // Decided here, before the call runs, by the same names the protocol uses
            // (`approve` / `reject`); anything else is refused rather than left to the
            // engine to read differently.
            let Some(id) = map.get("id").and_then(Value::as_str) else {
                return Err(refuse("the outbox entry id is missing"));
            };
            match map.get("decision").and_then(Value::as_str) {
                Some("reject") => Ok(()),
                Some("approve") => match risks.risk(id) {
                    Some(Risk::Low) => Ok(()),
                    Some(Risk::High) => Err(refuse(
                        "a high-risk outbox entry is approved on the machine; it can only be rejected from a remote device",
                    )),
                    None => Err(refuse(
                        "the outbox entry's risk is unknown; it can only be rejected from a remote device",
                    )),
                },
                _ => Err(refuse("only \"approve\" or \"reject\"")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only(scope: Scope) -> Scopes {
        [scope].into_iter().collect()
    }

    #[test]
    fn desktop_snapshot_is_closed_even_to_all_remote_scopes() {
        assert!(authorize(&Scopes::all(), "desktop.snapshot", None).is_err());
        assert!(authorize(&Scopes::all(), "desktop.apps", None).is_err());
    }

    #[test]
    fn the_list_should_have_no_duplicates() {
        for (i, r) in REMOTE_METHODS.iter().enumerate() {
            assert!(
                REMOTE_METHODS[i + 1..].iter().all(|o| o.method != r.method),
                "{} twice",
                r.method
            );
        }
    }

    #[test]
    fn each_scope_should_open_only_its_methods() {
        assert!(authorize(&only(Scope::Read), "sessions.list", None).is_ok());
        assert!(matches!(
            authorize(
                &only(Scope::Read),
                "sessions.send",
                Some(r#"{"id":"s","text":"x"}"#)
            ),
            Err(Forbidden::Scope { scope: "send", .. })
        ));
        assert!(matches!(
            authorize(
                &only(Scope::Send),
                "requests.answer",
                Some(r#"{"decision":"deny"}"#)
            ),
            Err(Forbidden::Scope {
                scope: "approve",
                ..
            })
        ));
        assert!(authorize(&Scopes::none(), "hello", None).is_ok());
    }

    #[test]
    fn only_allow_once_or_deny_should_pass() {
        let s = Scopes::all();
        let answer = |body: &str| authorize(&s, "requests.answer", Some(body));
        assert!(answer(r#"{"request_id":"r","decision":"allow_once"}"#).is_ok());
        assert!(answer(r#"{"request_id":"r","decision":"deny","message":"no"}"#).is_ok());
        assert!(answer(r#"{"request_id":"r","decision":"allow_once","remember":null}"#).is_ok());
        for bad in [
            r#"{"request_id":"r","decision":"allow_session"}"#,
            r#"{"request_id":"r","decision":"cancel"}"#,
            r#"{"request_id":"r"}"#,
            r#"{"request_id":"r","decision":"allow_once","remember":"project"}"#,
            r#"{"request_id":"r","decision":"allow_once","suggestion":0}"#,
            r#"{"request_id":"r","decision":"allow_once","updated_input":{"command":"rm"}}"#,
            r#"["allow_once"]"#,
            "not json",
        ] {
            assert!(
                matches!(answer(bad), Err(Forbidden::Params { .. })),
                "{bad} should be refused"
            );
        }
        assert!(matches!(
            authorize(&s, "requests.answer", None),
            Err(Forbidden::Params { .. })
        ));
    }

    #[test]
    fn without_an_outbox_no_approval_should_pass() {
        let s = Scopes::all();
        let body = |d: &str| format!(r#"{{"id":"e","decision":"{d}","operation_id":"o"}}"#);
        assert!(matches!(
            authorize(&s, "outbox.decide", Some(&body("approve"))),
            Err(Forbidden::Params { .. })
        ));
        assert!(authorize(&s, "outbox.decide", Some(&body("reject"))).is_ok());
    }

    #[test]
    fn a_remote_send_should_carry_no_attachments() {
        let s = Scopes::all();
        assert!(authorize(&s, "sessions.send", Some(r#"{"id":"s","text":"hi"}"#)).is_ok());
        assert!(
            authorize(
                &s,
                "sessions.send",
                Some(r#"{"id":"s","text":"hi","attachments":[]}"#)
            )
            .is_ok()
        );
        assert!(matches!(
            authorize(
                &s,
                "sessions.send",
                Some(r#"{"id":"s","text":"hi","attachments":["a"]}"#)
            ),
            Err(Forbidden::Params { .. })
        ));
    }
}
