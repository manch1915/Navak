use navak_core::event::{AgentEvent, ContentBlock, FeedItem, TokenUsage, ToolKind};
use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{DiffTarget, GitContent, GitDiff, GitFileDiff, GitFileStatus, GitHunk};

use super::context::{self, Category, Share};
use super::*;
use crate::engine::{ActionError, PanelOp, PanelReply};

fn hunk(lines: &[&str]) -> GitHunk {
    GitHunk {
        id: "0".repeat(16),
        old_start: 1,
        old_lines: 1,
        new_start: 1,
        new_lines: 1,
        section: String::new(),
        lines: lines.iter().map(|line| (*line).to_owned()).collect(),
        crlf: false,
        no_newline: Vec::new(),
        mark: None,
    }
}

fn file(path: &str, lines: &[&str]) -> GitFileDiff {
    GitFileDiff {
        path: path.to_owned(),
        old_path: None,
        status: GitFileStatus::Modified,
        similarity: None,
        content: GitContent::Text,
        hunks: vec![hunk(lines)],
        truncated: false,
        revision: String::new(),
    }
}

fn diff(target: DiffTarget, files: Vec<GitFileDiff>) -> GitDiff {
    GitDiff {
        target,
        base: None,
        files,
        truncated: false,
    }
}

#[test]
fn the_cards_fold_into_the_rail_below_1280_px() {
    assert_eq!(placement(1279.), Placement::Rail);
    assert_eq!(placement(1084.), Placement::Rail);
    assert_eq!(placement(1280.), Placement::Cards);
    assert_eq!(placement(1904.), Placement::Cards);
}

#[test]
fn changes_join_staged_and_unstaged_lines_by_file_most_changed_first() {
    let unstaged = diff(
        DiffTarget::Unstaged,
        vec![
            file("a.rs", &["+x", " y", "-z"]),
            file("b.rs", &["+1", "+2", "+3", "+4"]),
        ],
    );
    let staged = diff(DiffTarget::Staged, vec![file("a.rs", &["+s", "+t", "+u"])]);
    let summary = ChangeSummary::of(&[&unstaged, &staged]);
    assert_eq!(
        summary.files,
        vec![
            FileChange {
                path: "a.rs".into(),
                added: 4,
                removed: 1
            },
            FileChange {
                path: "b.rs".into(),
                added: 4,
                removed: 0
            },
        ]
    );
    assert_eq!(summary.totals(), (8, 1));
    assert!(!summary.truncated);
}

#[test]
fn following_a_session_reads_both_diffs_and_the_answers_make_a_summary() {
    let mut model = CardsModel::new();
    let asks = model.follow(Some(SessionId("s1".into())), 0);
    assert_eq!(asks.len(), 2);
    assert!(asks.iter().all(|ask| CardsModel::owns(ask.request)));
    assert!(
        asks.iter()
            .all(|ask| !crate::resources::ResourcesPanel::owns(ask.request))
    );
    assert!(matches!(&asks[0].op, PanelOp::GitDiff(q) if q.target == DiffTarget::Unstaged));
    assert!(matches!(&asks[1].op, PanelOp::GitDiff(q) if q.target == DiffTarget::Staged));
    assert_eq!(model.changes(), &ChangesState::Unknown);
    let unstaged = diff(DiffTarget::Unstaged, vec![file("a.rs", &["+x"])]);
    assert!(
        model
            .on_answer(
                asks[0].request,
                Ok(PanelReply::GitDiff(Box::new(unstaged))),
                1
            )
            .is_empty()
    );
    // Still one read out: nothing shown half-joined.
    assert_eq!(model.changes(), &ChangesState::Unknown);
    // A staged diff that fails leaves the unstaged one standing.
    model.on_answer(asks[1].request, Err(ActionError::Failed), 2);
    match model.changes() {
        ChangesState::Ready(summary) => assert_eq!(summary.totals(), (1, 0)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_answer_about_a_session_left_is_dropped() {
    let mut model = CardsModel::new();
    let first = model.follow(Some(SessionId("s1".into())), 0);
    let second = model.follow(Some(SessionId("s2".into())), 1);
    assert_eq!(second.len(), 2);
    let old = diff(DiffTarget::Unstaged, vec![file("old.rs", &["+x"])]);
    model.on_answer(first[0].request, Ok(PanelReply::GitDiff(Box::new(old))), 2);
    assert_eq!(model.changes(), &ChangesState::Unknown);
    // The same session again reads nothing.
    assert!(model.follow(Some(SessionId("s2".into())), 3).is_empty());
}

#[test]
fn a_failed_unstaged_read_says_so() {
    let mut model = CardsModel::new();
    let asks = model.follow(Some(SessionId("s1".into())), 0);
    model.on_answer(asks[0].request, Err(ActionError::Rejected), 1);
    model.on_answer(asks[1].request, Err(ActionError::Rejected), 1);
    assert_eq!(
        model.changes(),
        &ChangesState::Failed(ActionError::Rejected)
    );
}

#[test]
fn nudges_read_again_at_most_every_few_seconds_and_never_twice_at_once() {
    let session = SessionId("s1".into());
    let mut model = CardsModel::new();
    let asks = model.follow(Some(session.clone()), 0);
    // Under way: remembered, nothing sent.
    assert_eq!(model.nudge(&session, 100), Nudge::Nothing);
    let empty = || {
        Ok(PanelReply::GitDiff(Box::new(diff(
            DiffTarget::Unstaged,
            Vec::new(),
        ))))
    };
    assert!(model.on_answer(asks[0].request, empty(), 200).is_empty());
    // The last answer brings the read owed meanwhile.
    let again = model.on_answer(asks[1].request, empty(), 300);
    assert_eq!(again.len(), 2);
    for ask in &again {
        model.on_answer(ask.request, empty(), 400);
    }
    // Too soon after the read at 300: wait, once.
    assert_eq!(
        model.nudge(&session, 1_000),
        Nudge::Later(REREAD_EVERY - 700)
    );
    assert_eq!(model.nudge(&session, 1_500), Nudge::Nothing);
    assert_eq!(model.catch_up(3_300).len(), 2);
    // Another session's changes are not ours.
    assert_eq!(model.nudge(&SessionId("s2".into()), 9_000), Nudge::Nothing);
}

#[test]
fn the_card_lists_down_servers_failed_first() {
    use navak_core::mcp::{Policy, ServerName, ServerStatus};
    let row = |name: &str, state: ServerState, error: Option<&str>| ServerRow {
        status: ServerStatus {
            name: ServerName::new(name).unwrap(),
            state,
            policy: Policy::Parallel,
            pid: None,
            tool_count: None,
            in_flight: 0,
            queued: 0,
            restarts: 0,
            last_error: error.map(str::to_owned),
            last_used_at: None,
            catalog_cached: false,
            lease_holder: None,
            queue: Vec::new(),
            next_attempt_at: None,
            calls: None,
            errors: None,
            last_error_at: None,
            memory: None,
        },
        running: None,
        outcome: None,
    };
    let servers = vec![
        row("alpha", ServerState::Backoff, Some("closed")),
        row("beta", ServerState::Running, None),
        row("gamma", ServerState::Failed, Some("  ")),
        row("delta", ServerState::Stopped, None),
    ];
    let down = down_servers(&servers);
    assert_eq!(
        down,
        vec![
            DownServer {
                name: "gamma".into(),
                failed: true,
                error: None
            },
            DownServer {
                name: "alpha".into(),
                failed: false,
                error: Some("closed".into())
            },
        ]
    );
}

#[test]
fn the_outbox_card_shows_the_oldest_two_waiting() {
    let entry = |id: &str| -> navak_core::outbox::OutboxEntry {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "session_id": "s1",
            "class": "git.push",
            "recipient": "origin/main",
            "text": "git push",
            "source": "agent",
            "idempotency_key": id,
            "state": "pending",
            "created_at": 0,
        }))
        .unwrap()
    };
    // Newest first, as the model keeps them.
    let pending = vec![entry("newest"), entry("middle"), entry("oldest")];
    let shown: Vec<&str> = outbox_shown(&pending)
        .iter()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(shown, vec!["oldest", "middle"]);
}

fn assistant(text: &str, tools: &[(&str, &str, Option<ToolKind>)], used: Option<u64>) -> FeedItem {
    let mut blocks = vec![ContentBlock::Text {
        text: text.to_owned(),
    }];
    for (id, name, kind) in tools {
        blocks.push(ContentBlock::ToolUse {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            input: serde_json::Value::Null,
            tool_kind: *kind,
            canonical: None,
        });
    }
    FeedItem {
        at: None,
        seq: None,
        event: AgentEvent::AssistantMessage {
            blocks,
            parent_tool_use_id: None,
            id: None,
            usage: used.map(|used| TokenUsage {
                input_tokens: used,
                ..TokenUsage::default()
            }),
        },
    }
}

fn result(id: &str, bytes: usize) -> FeedItem {
    FeedItem {
        at: None,
        seq: None,
        event: AgentEvent::ToolResult {
            tool_use_id: id.to_owned(),
            content: "x".repeat(bytes),
            is_error: false,
            parent_tool_use_id: None,
            id: None,
            truncated: None,
            images: Vec::new(),
            tasks: None,
            tool_kind: None,
        },
    }
}

#[test]
fn context_shares_add_up_to_100_and_the_rest_is_instructions() {
    let items = vec![
        assistant(
            "",
            &[
                ("r", "Read", Some(ToolKind::Read)),
                ("b", "Bash", None),
                ("m", "mcp__docs__search", None),
            ],
            None,
        ),
        result("r", 40_000),
        result("b", 20_000),
        result("m", 4_000),
        assistant("done", &[], Some(50_000)),
    ];
    let ctx = context::estimate(&items, AgentKind::Claude).unwrap();
    assert_eq!(ctx.used, 50_000);
    assert_eq!(ctx.window, 200_000);
    assert_eq!(ctx.percent(), 25);
    let total: u32 = ctx.shares.iter().map(|s| u32::from(s.percent)).sum();
    assert_eq!(total, 100);
    let of = |c: Category| {
        ctx.shares
            .iter()
            .find(|s| s.category == c)
            .map(|s| s.percent)
    };
    assert_eq!(of(Category::Files), Some(20));
    assert_eq!(of(Category::Commands), Some(10));
    assert_eq!(of(Category::Mcp), Some(2));
    assert!(of(Category::System).unwrap() > 60);
}

#[test]
fn a_custom_model_shows_its_reported_tokens_without_a_subscription_window() {
    use context::SessionContext;

    let mut items = vec![assistant("done", &[], Some(50_000))];
    assert_eq!(
        context::for_session(&items, None),
        Some(SessionContext::Tokens(50_000))
    );
    assert!(
        matches!(context::for_session(&items, Some(AgentKind::Codex)), Some(SessionContext::Window(ctx)) if ctx.window == 272_000)
    );
    items.push(FeedItem {
        at: None,
        seq: None,
        event: AgentEvent::SessionStarted(Default::default()),
    });
    assert_eq!(context::for_session(&items, None), None);
}

#[test]
fn no_usage_means_no_context_and_a_1m_model_has_a_larger_window() {
    assert_eq!(
        context::estimate(&[assistant("hi", &[], None)], AgentKind::Claude),
        None
    );
    assert_eq!(
        context::window_of(AgentKind::Claude, Some("claude-opus[1m]")),
        1_000_000
    );
    assert_eq!(context::window_of(AgentKind::Codex, None), 272_000);
}

#[test]
fn estimates_above_the_reported_use_are_scaled_down_and_round_to_100() {
    let shares = context::shares(
        1_000,
        &[
            (Category::Files, 1_500),
            (Category::Conversation, 1_500),
            (Category::Commands, 1),
        ],
    );
    let total: u32 = shares.iter().map(|s| u32::from(s.percent)).sum();
    assert_eq!(total, 100);
    assert!(!shares.iter().any(|s| s.category == Category::System));
    assert_eq!(
        shares.iter().find(|s| s.category == Category::Files),
        Some(&Share {
            category: Category::Files,
            percent: 50
        })
    );
}

#[test]
fn a_compaction_clears_what_the_feed_counted() {
    let items = vec![
        assistant("", &[("r", "Read", None)], None),
        result("r", 400_000),
        FeedItem {
            at: None,
            seq: None,
            event: AgentEvent::ContextCompacted,
        },
        assistant("after", &[], Some(10_000)),
    ];
    let ctx = context::estimate(&items, AgentKind::Claude).unwrap();
    assert!(!ctx.shares.iter().any(|s| s.category == Category::Files));
}

#[test]
fn a_result_that_names_its_kind_counts_by_it() {
    let mut shell = result("x", 40_000);
    if let AgentEvent::ToolResult { tool_kind, .. } = &mut shell.event {
        *tool_kind = Some(ToolKind::Shell);
    }
    // The call is not in the feed: only the result's own kind tells.
    let items = vec![shell, assistant("", &[], Some(20_000))];
    let ctx = context::estimate(&items, AgentKind::Codex).unwrap();
    assert!(
        ctx.shares
            .iter()
            .any(|s| s.category == Category::Commands && s.percent == 50)
    );
}
