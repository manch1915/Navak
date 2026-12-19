//! Models, the sandbox check, a thread's history and the thread list, read
//! from real, sanitized `codex app-server` recordings (`models.jsonl`,
//! `history.jsonl`, `history_resume.jsonl`, made by `record.py` with Codex
//! 0.173.0).

use std::collections::BTreeSet;
use std::path::PathBuf;

use navak_agents::codex::history::{page_of, threads_of};
use navak_agents::codex::models::models_of;
use navak_agents::codex::{Incoming, Translator, classify};
use serde_json::Value;

fn messages(name: &str) -> Vec<Incoming> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/codex")
        .join(format!("{name}.jsonl"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .lines()
        .map(|line| classify(line).unwrap_or_else(|err| panic!("{name}: {err}")))
        .collect()
}

/// The result of our request `id`.
fn result(name: &str, id: i64) -> Value {
    messages(name)
        .into_iter()
        .find_map(|message| match message {
            Incoming::Response { id: got, result }
                if got == navak_agents::codex::RpcId::Number(id) =>
            {
                Some(result)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("{name}: no answer to request {id}"))
}

#[test]
fn the_recorded_model_list_should_give_visible_models_with_their_efforts() {
    let (models, next) = models_of(result("models", 3)).unwrap();

    assert!(models.len() >= 2, "{models:?}");
    assert!(models.iter().all(|m| !m.value.is_empty()));
    assert!(models.iter().any(|m| m.value == "fixture-small"));
    assert!(
        models
            .iter()
            .all(|m| m.effort_levels.iter().any(|e| e == "low")),
        "{models:?}"
    );
    assert_eq!(next, None);
}

#[test]
fn the_recorded_sandbox_check_should_be_ready() {
    assert_eq!(result("models", 2)["status"], "ready");
}

#[test]
fn a_history_page_should_have_the_keys_of_the_live_items() {
    let page = page_of(result("history", 4)).unwrap();

    // What the live turn showed, through the live translation.
    let mut translator = Translator::new();
    let mut live = BTreeSet::new();
    for message in messages("history") {
        if let Incoming::Notification { method, params } = message {
            for output in translator.notification(&method, params) {
                if let navak_agents::codex::Output::Event(event) = output
                    && let Some(key) = event.item_key()
                    && !key.starts_with("t:")
                {
                    live.insert(key);
                }
            }
        }
    }
    let read: BTreeSet<_> = page
        .items
        .iter()
        .filter_map(|item| item.event.item_key())
        .collect();

    assert_eq!(read, live);
    assert_eq!(read.len(), 2, "{read:?}");
    assert!(page.items.iter().all(|item| item.at.is_some()));
    assert_eq!(page.next_cursor, None);
}

#[test]
fn the_thread_list_of_a_folder_should_name_the_thread() {
    let threads = threads_of(result("history", 5)).unwrap();
    let started = result("history", 2);

    assert_eq!(threads.threads.len(), 1);
    assert_eq!(
        Some(threads.threads[0].id.as_str()),
        started.pointer("/thread/id").and_then(Value::as_str)
    );
    assert!(threads.threads[0].preview.contains("pong"));
}

#[test]
fn a_resumed_thread_should_read_from_a_new_process_and_delete() {
    let resumed = result("history_resume", 2);
    let page = page_of(result("history_resume", 3)).unwrap();
    let deleted = result("history_resume", 4);

    assert!(resumed.pointer("/thread/id").is_some());
    assert_eq!(page.items.len(), 1);
    assert!(page.next_cursor.is_some(), "the user message is older");
    assert_eq!(deleted, serde_json::json!({}));
}
