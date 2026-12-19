//! The allow-list against the real protocol: every method the engine understands is
//! refused to a remote client unless it is on the list on purpose.

#![allow(clippy::unwrap_used)]

use navak_ipc::Call;
use navak_remote::{Forbidden, REMOTE_METHODS, Scopes, authorize};

/// The methods a remote client may call. Changing this list is a security decision: add a
/// method here and to `REMOTE_METHODS` together, with a reason in `docs/DECISIONS.md`.
const EXPECTED: &[&str] = &[
    "hello",
    "sessions.list",
    "sessions.get",
    "sessions.summaries",
    "sessions.transcript",
    "summaries.subscribe",
    "summaries.unsubscribe",
    "events.subscribe",
    "events.unsubscribe",
    "events.resume",
    "queue.list",
    "requests.list",
    "outbox.list",
    "outbox.get",
    "sessions.send",
    "queue.edit",
    "queue.move",
    "queue.cancel",
    "requests.answer",
    "outbox.decide",
];

#[test]
fn a_new_protocol_method_should_be_forbidden_by_default() {
    let all = Scopes::all();
    for method in Call::METHODS {
        if EXPECTED.contains(method) {
            continue;
        }
        assert_eq!(
            authorize(&all, method, None),
            Err(Forbidden::Method((*method).to_owned())),
            "`{method}` must stay local"
        );
    }
    // A method that does not exist yet is refused the same way.
    assert_eq!(
        authorize(&all, "engine.future_method", Some("{}")),
        Err(Forbidden::Method("engine.future_method".into()))
    );
}

#[test]
fn the_allow_list_should_be_exactly_the_reviewed_one() {
    let listed: Vec<&str> = REMOTE_METHODS.iter().map(|r| r.method).collect();
    assert_eq!(listed, EXPECTED);
}

#[test]
fn every_allowed_method_should_exist_in_the_protocol() {
    for rule in REMOTE_METHODS {
        assert!(
            Call::METHODS.contains(&rule.method),
            "`{}` is not a protocol method (renamed?)",
            rule.method
        );
    }
}

#[test]
fn dangerous_methods_should_never_be_remote() {
    let all = Scopes::all();
    for method in [
        "sync.theme",
        "engine.shutdown",
        "engine.prepare_update",
        "devices.list",
        "devices.revoke",
        "mcp.secret.set",
        "mcp.secret.list",
        "mcp.secret.remove",
        "providers.set_key",
        "providers.save",
        "sessions.configure",
        "rules.save",
        "rules.delete",
        "schedule.save",
        "hook.check",
        "terminals.input",
        "files.read",
        "git.commit",
        "sessions.kill",
        "sessions.delete",
        "attachments.put",
    ] {
        assert!(Call::METHODS.contains(&method), "{method} renamed?");
        assert!(
            matches!(authorize(&all, method, None), Err(Forbidden::Method(_))),
            "{method}"
        );
    }
}
