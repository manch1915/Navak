use std::collections::HashMap;
use std::time::{Duration, Instant};

use navak_core::event::{ContentBlock, ImageRef, TokenUsage, Truncation, TurnOutcome, TurnSummary};
use serde_json::{Value, json};

use super::*;

// ---- building blocks -------------------------------------------------------

pub(crate) fn user(id: &str, text: &str) -> AgentEvent {
    AgentEvent::UserMessage {
        id: Some(id.to_owned()),
        text: text.to_owned(),
        truncated: None,
        images: Vec::new(),
    }
}

pub(crate) fn message(
    id: Option<&str>,
    blocks: Vec<ContentBlock>,
    parent: Option<&str>,
) -> AgentEvent {
    AgentEvent::AssistantMessage {
        blocks,
        parent_tool_use_id: parent.map(str::to_owned),
        id: id.map(str::to_owned),
        usage: None,
    }
}

pub(crate) fn answer(id: &str, text: &str) -> AgentEvent {
    message(
        Some(id),
        vec![ContentBlock::Text {
            text: text.to_owned(),
        }],
        None,
    )
}

pub(crate) fn thought(id: &str, text: &str) -> AgentEvent {
    message(
        Some(id),
        vec![ContentBlock::Thinking {
            text: text.to_owned(),
        }],
        None,
    )
}

pub(crate) fn call(id: &str, tool: &str, name: &str, input: Value) -> AgentEvent {
    message(
        Some(id),
        vec![ContentBlock::ToolUse {
            tool_kind: None,
            canonical: None,
            id: tool.to_owned(),
            name: name.to_owned(),
            input,
        }],
        None,
    )
}

fn sub_call(id: &str, parent: &str, tool: &str) -> AgentEvent {
    message(
        Some(id),
        vec![ContentBlock::ToolUse {
            tool_kind: None,
            canonical: None,
            id: tool.to_owned(),
            name: "Read".to_owned(),
            input: json!({ "file_path": "/tmp/demo/x.rs" }),
        }],
        Some(parent),
    )
}

pub(crate) fn result(tool: &str, content: &str, is_error: bool) -> AgentEvent {
    AgentEvent::ToolResult {
        tool_kind: None,
        tool_use_id: tool.to_owned(),
        content: content.to_owned(),
        is_error,
        parent_tool_use_id: None,
        id: Some(format!("u-{tool}")),
        truncated: None,
        images: Vec::new(),
        tasks: None,
    }
}

pub(crate) fn turn_end(id: Option<&str>) -> AgentEvent {
    AgentEvent::TurnCompleted(TurnSummary {
        outcome: TurnOutcome::Completed,
        result: None,
        terminal_reason: None,
        duration_ms: 8_400,
        total_cost_usd: None,
        session_id: Some("s".to_owned()),
        turn_id: None,
        usage: Some(TokenUsage {
            input_tokens: 10,
            output_tokens: 20,
            cache_read_input_tokens: 300,
            cache_creation_input_tokens: 0,
        }),
        duration_api_ms: None,
        num_turns: Some(2),
        id: id.map(str::to_owned),
    })
}

pub(crate) fn text_delta(text: &str) -> AgentEvent {
    AgentEvent::TextDelta {
        text: text.to_owned(),
        parent_tool_use_id: None,
    }
}

pub(crate) fn thinking_delta(text: &str) -> AgentEvent {
    AgentEvent::ThinkingDelta {
        text: text.to_owned(),
        parent_tool_use_id: None,
    }
}

pub(crate) fn started(tool: &str, name: &str) -> AgentEvent {
    AgentEvent::ToolCallStarted {
        tool_kind: None,
        canonical: None,
        id: tool.to_owned(),
        name: name.to_owned(),
        parent_tool_use_id: None,
    }
}

pub(crate) fn input_delta(json: &str) -> AgentEvent {
    AgentEvent::ToolInputDelta {
        partial_json: json.to_owned(),
        parent_tool_use_id: None,
    }
}

pub(crate) fn items(events: Vec<AgentEvent>) -> Vec<FeedItem> {
    events
        .into_iter()
        .map(|event| FeedItem {
            at: None,
            seq: None,
            event,
        })
        .collect()
}

pub(crate) fn position(seq: u64) -> StreamPosition {
    StreamPosition {
        epoch: "e".to_owned(),
        seq,
    }
}

pub(crate) fn page(
    events: Vec<AgentEvent>,
    cursor: Option<&str>,
    live: Option<u64>,
) -> TranscriptPage {
    TranscriptPage {
        items: items(events),
        next_cursor: cursor.map(str::to_owned),
        live: live.map(position),
    }
}

pub(crate) fn opened(events: Vec<AgentEvent>) -> Feed {
    let mut feed = Feed::new();
    feed.open(page(events, None, Some(0)));
    feed
}

pub(crate) fn live(feed: &mut Feed, events: impl IntoIterator<Item = AgentEvent>) {
    for event in events {
        let seq = feed.position().map_or(1, |p| p.seq + 1);
        feed.apply(Some(seq), None, event);
    }
}

/// One row as text, for comparing feeds: what it shows and where it sits.
fn row(feed: &Feed, index: usize, with_state: bool) -> String {
    let Some(view) = feed.entry(index) else {
        return "?".to_owned();
    };
    let shown = match view {
        EntryView::User { text, .. } => format!("user {text}"),
        EntryView::AgentText { text, streaming } => format!("text {text} {streaming}"),
        EntryView::Thinking { text, streaming } => format!("thinking {text} {streaming}"),
        EntryView::Tool(card) => format!(
            "tool {} {:?} input={} partial={:?} result={:?} steps={} streaming={} {:?}",
            card.id,
            card.name,
            card.input.is_some(),
            card.partial_input,
            card.result.as_ref().map(|r| (r.content, r.is_error)),
            card.sub_steps,
            card.streaming,
            card.summary(),
        ),
        EntryView::TurnEnd(summary) => format!("end {}", summary.duration_ms),
        EntryView::Compacted => "compacted".to_owned(),
        EntryView::Unknown { wire_type } => format!("unknown {wire_type}"),
    };
    let node = feed.node(index).map(|n| {
        let turn = feed.index_of(n.turn).map(|at| key_text(feed, at));
        (turn, n.role)
    });
    let mut text = format!("{} | {shown} | {node:?}", key_text(feed, index));
    if with_state {
        text.push_str(&format!(" | open={}", feed.is_expanded(index)));
    }
    text
}

/// The row's key with ids replaced by the keys they stand for, so two
/// feeds built differently compare equal.
fn key_text(feed: &Feed, index: usize) -> String {
    let Some(id) = feed.id_at(index) else {
        return "?".to_owned();
    };
    key_name(feed, id)
}

fn key_name(feed: &Feed, id: EntryId) -> String {
    match feed.key(id) {
        Some(EntryKey::Item { kind, id, block }) => format!("{kind:?}:{id}#{block}"),
        Some(EntryKey::Tool(tool)) => format!("tool:{tool}"),
        Some(EntryKey::After { after, nth }) => format!(
            "after({})+{nth}",
            after.map_or("start".to_owned(), |a| key_name(feed, a))
        ),
        Some(EntryKey::Live(_)) => "live".to_owned(),
        None => "?".to_owned(),
    }
}

fn rows(feed: &Feed, with_state: bool) -> Vec<String> {
    (0..feed.len()).map(|i| row(feed, i, with_state)).collect()
}

fn kinds(feed: &Feed) -> Vec<String> {
    (0..feed.len())
        .map(|i| match feed.entry(i) {
            Some(EntryView::User { .. }) => "user".to_owned(),
            Some(EntryView::AgentText { .. }) => "text".to_owned(),
            Some(EntryView::Thinking { .. }) => "thinking".to_owned(),
            Some(EntryView::Tool(card)) => format!("tool:{}", card.id),
            Some(EntryView::TurnEnd(_)) => "end".to_owned(),
            Some(EntryView::Compacted) => "compacted".to_owned(),
            Some(EntryView::Unknown { .. }) | None => "unknown".to_owned(),
        })
        .collect()
}

fn roles(feed: &Feed) -> Vec<NodeRole> {
    (0..feed.len())
        .filter_map(|i| feed.node(i).map(|n| n.role))
        .collect()
}

fn one_turn() -> Vec<AgentEvent> {
    vec![
        user("u1", "hello"),
        thought("a1", "let me look"),
        call(
            "a2",
            "t1",
            "Read",
            json!({ "file_path": "/tmp/demo/lib.rs" }),
        ),
        result("t1", "1\tone\n2\ttwo", false),
        answer("a3", "done"),
        turn_end(Some("e1")),
    ]
}

// ---- rows ---------------------------------------------------------------

#[test]
fn a_turn_becomes_rows_on_one_line() {
    let feed = opened(one_turn());
    assert_eq!(kinds(&feed), ["user", "thinking", "tool:t1", "text", "end"]);
    assert_eq!(
        roles(&feed),
        [
            NodeRole::First,
            NodeRole::Middle,
            NodeRole::Middle,
            NodeRole::Middle,
            NodeRole::Last
        ]
    );
    let turn = feed.id_at(0);
    assert!((0..feed.len()).all(|i| feed.node(i).map(|n| n.turn) == turn));
}

#[test]
fn a_result_joins_the_card_of_its_call() {
    let feed = opened(one_turn());
    let Some(EntryView::Tool(card)) = feed.entry(2) else {
        panic!("row 2 is not a card");
    };
    assert_eq!(card.name, Some("Read"));
    assert_eq!(
        card.result.as_ref().map(|r| r.content),
        Some("1\tone\n2\ttwo")
    );
    assert_eq!(
        card.summary(),
        ToolSummary {
            kind: ToolKind::Read,
            subject: "lib.rs".to_owned(),
            detail: Some(Detail::Lines(2)),
        }
    );
    assert!(!card.is_error());
}

/// Codex's command as the engine sends it since protocol 1.15: kind and
/// shared input on the call and the kind on the result.
fn codex_command() -> (AgentEvent, AgentEvent, AgentEvent) {
    use navak_core::event::{ToolInput, ToolKind as AgentKind};
    let shared = || {
        Some(Box::new(ToolInput {
            command: Some("dir /b".to_owned()),
            ..ToolInput::default()
        }))
    };
    let start = AgentEvent::ToolCallStarted {
        tool_kind: Some(AgentKind::Shell),
        canonical: shared(),
        id: "c1".to_owned(),
        name: "commandExecution".to_owned(),
        parent_tool_use_id: None,
    };
    let call = message(
        Some("a-c1"),
        vec![ContentBlock::ToolUse {
            tool_kind: Some(AgentKind::Shell),
            canonical: shared(),
            id: "c1".to_owned(),
            name: "commandExecution".to_owned(),
            input: json!({ "command": "dir /b", "cwd": "C:\\w", "commandActions": [] }),
        }],
        None,
    );
    let mut done = result("c1", "a\nb", false);
    if let AgentEvent::ToolResult { tool_kind, .. } = &mut done {
        *tool_kind = Some(AgentKind::Shell);
    }
    (start, call, done)
}

#[test]
fn a_codex_command_is_a_command_card_by_its_kind_while_streaming_and_finished() {
    let (start, call, done) = codex_command();
    let mut feed = opened(vec![user("u1", "go")]);
    live(&mut feed, [start]);
    let Some(EntryView::Tool(card)) = feed.entry(1) else {
        panic!("row 1 is not a card");
    };
    assert!(card.streaming);
    // The shared input comes with the start: the command shows at once.
    assert_eq!(card.summary().kind, ToolKind::Command);
    assert_eq!(card.summary().subject, "dir /b");
    live(&mut feed, [call, done]);
    let Some(EntryView::Tool(card)) = feed.entry(1) else {
        panic!("row 1 is not a card");
    };
    assert_eq!(
        card.summary(),
        ToolSummary {
            kind: ToolKind::Command,
            subject: "dir /b".to_owned(),
            detail: Some(Detail::Lines(2)),
        }
    );
}

#[test]
fn a_codex_result_without_its_call_still_has_its_kind() {
    let (_, _, done) = codex_command();
    // The call is on an older page: only the result is loaded.
    let feed = opened(vec![done]);
    let Some(EntryView::Tool(card)) = feed.entry(0) else {
        panic!("row 0 is not a card");
    };
    assert_eq!(card.name, None);
    assert_eq!(card.summary().kind, ToolKind::Command);
}

#[test]
fn an_error_result_marks_the_card() {
    let feed = opened(vec![
        user("u1", "go"),
        call("a1", "t1", "Bash", json!({ "command": "false" })),
        result("t1", "exit 1", true),
    ]);
    let Some(EntryView::Tool(card)) = feed.entry(1) else {
        panic!("row 1 is not a card");
    };
    assert!(card.is_error());
    assert_eq!(card.summary().detail, None);
}

#[test]
fn a_message_of_several_blocks_gives_a_row_per_block() {
    let feed = opened(vec![message(
        Some("a1"),
        vec![
            ContentBlock::Thinking {
                text: "hm".to_owned(),
            },
            ContentBlock::Text {
                text: "so".to_owned(),
            },
            ContentBlock::ToolUse {
                tool_kind: None,
                canonical: None,
                id: "t1".to_owned(),
                name: "Glob".to_owned(),
                input: json!({ "pattern": "*.rs" }),
            },
            ContentBlock::Other {
                wire_type: "image".to_owned(),
            },
        ],
        None,
    )]);
    assert_eq!(kinds(&feed), ["thinking", "text", "tool:t1", "unknown"]);
    assert_eq!(
        feed.entry(3),
        Some(EntryView::Unknown { wire_type: "image" })
    );
}

#[test]
fn user_pictures_and_cut_text_pass_through() {
    let picture = ImageRef {
        id: "u:x:0".to_owned(),
        media_type: "image/png".to_owned(),
        bytes: 10,
        width: Some(2),
        height: Some(3),
    };
    let cut = Truncation {
        total_bytes: 20_000,
        head_bytes: 12_288,
    };
    let feed = opened(vec![AgentEvent::UserMessage {
        id: Some("u1".to_owned()),
        text: "start…end".to_owned(),
        truncated: Some(cut),
        images: vec![picture.clone()],
    }]);
    assert_eq!(
        feed.entry(0),
        Some(EntryView::User {
            text: "start…end",
            truncated: Some(cut),
            images: std::slice::from_ref(&picture),
        })
    );
}

#[test]
fn the_turn_end_shows_duration_and_tokens() {
    let feed = opened(one_turn());
    let Some(EntryView::TurnEnd(summary)) = feed.entry(4) else {
        panic!("row 4 is not a turn end");
    };
    assert_eq!(summary.duration_ms, 8_400);
    assert_eq!(summary.usage.map(|u| u.context_tokens()), Some(310));
}

#[test]
fn compaction_stands_alone_and_starts_a_new_turn() {
    let feed = opened(vec![
        user("u1", "a"),
        answer("a1", "b"),
        AgentEvent::ContextCompacted,
        answer("a2", "c"),
    ]);
    assert_eq!(
        roles(&feed),
        [
            NodeRole::First,
            NodeRole::Last,
            NodeRole::Only,
            NodeRole::Only
        ]
    );
    assert_eq!(
        feed.key(feed.id_at(2).unwrap_or(EntryId(0))),
        Some(&EntryKey::After {
            after: feed.id_at(1),
            nth: 0
        })
    );
}

#[test]
fn sub_agent_messages_count_steps_on_their_card() {
    let mut feed = opened(vec![
        user("u1", "go"),
        call("a1", "t1", "Task", json!({ "description": "Look around" })),
    ]);
    live(
        &mut feed,
        [
            sub_call("s1", "t1", "x1"),
            sub_call("s2", "t1", "x2"),
            message(
                Some("s3"),
                vec![ContentBlock::Text {
                    text: "sub text".to_owned(),
                }],
                Some("t1"),
            ),
        ],
    );
    assert_eq!(kinds(&feed), ["user", "tool:t1"]);
    let Some(EntryView::Tool(card)) = feed.entry(1) else {
        panic!("row 1 is not a card");
    };
    assert_eq!(card.summary().detail, Some(Detail::Steps(2)));
}

// ---- joining pages and the live stream -----------------------------------

#[test]
fn a_result_whose_call_is_on_an_older_page_joins_it_when_the_page_arrives() {
    let mut feed = Feed::new();
    feed.open(page(
        vec![result("t1", "ok", false), answer("a3", "done")],
        Some("c"),
        Some(0),
    ));
    assert_eq!(kinds(&feed), ["tool:t1", "text"]);
    let card = feed.id_at(0);
    feed.take_changes();

    feed.prepend(page(
        vec![
            user("u1", "hi"),
            call("a2", "t1", "Bash", json!({ "command": "ls" })),
        ],
        None,
        None,
    ));
    assert_eq!(kinds(&feed), ["user", "tool:t1", "text"]);
    assert_eq!(feed.id_at(1), card, "the card keeps its id");
    let changes = feed.take_changes();
    assert_eq!(
        changes.diff.splices,
        [Splice {
            old: 0..0,
            new: 0..1
        }]
    );
    assert_eq!(changes.prepended, 1);
    assert!(
        changes.diff.updated.contains(&1),
        "the card now has its call"
    );
}

#[test]
fn a_page_on_top_is_one_splice_at_the_start() {
    let mut turns: Vec<AgentEvent> = Vec::new();
    for n in 0..6 {
        turns.push(user(&format!("u{n}"), "q"));
        turns.push(answer(&format!("a{n}"), "a"));
        turns.push(turn_end(Some(&format!("e{n}"))));
    }
    let mut feed = Feed::new();
    feed.open(page(turns[9..].to_vec(), Some("9"), Some(0)));
    feed.take_changes();
    feed.prepend(page(turns[..9].to_vec(), None, None));
    let changes = feed.take_changes();
    assert_eq!(
        changes.diff.splices,
        [Splice {
            old: 0..0,
            new: 0..9
        }]
    );
    assert!(
        changes.diff.updated.is_empty(),
        "{:?}",
        changes.diff.updated
    );
    assert_eq!(feed.older_cursor(), None);
}

#[test]
fn a_page_that_starts_mid_turn_relinks_the_turn_when_its_start_arrives() {
    let mut feed = Feed::new();
    feed.open(page(
        vec![answer("a1", "x"), turn_end(Some("e1"))],
        Some("c"),
        Some(0),
    ));
    feed.take_changes();
    feed.prepend(page(vec![user("u1", "q")], None, None));
    assert_eq!(
        roles(&feed),
        [NodeRole::First, NodeRole::Middle, NodeRole::Last]
    );
    let changes = feed.take_changes();
    assert_eq!(changes.diff.updated, [1, 2], "the old rows joined the turn");
}

#[test]
fn an_event_already_covered_is_dropped() {
    let mut feed = Feed::new();
    feed.open(page(one_turn(), None, Some(10)));
    feed.take_changes();
    let applied = feed.apply(Some(9), None, answer("zz", "late"));
    assert_eq!(applied, Applied::Stale);
    assert!(!feed.has_changes());
    assert_eq!(feed.len(), 5);
}

#[test]
fn an_item_the_page_already_had_is_replaced_in_place() {
    let mut feed = Feed::new();
    feed.open(page(one_turn(), None, Some(3)));
    let before = rows(&feed, true);
    feed.take_changes();
    let applied = feed.apply(Some(4), None, answer("a3", "done"));
    assert_eq!(applied, Applied::Replaced);
    assert_eq!(rows(&feed, true), before);
    let changes = feed.take_changes();
    assert!(changes.diff.splices.is_empty());
    assert_eq!(changes.diff.updated, [3]);
}

#[test]
fn a_gap_reload_keeps_ids_and_expansion() {
    let mut feed = opened(one_turn());
    feed.set_expanded(2, true);
    let ids: Vec<_> = (0..feed.len()).filter_map(|i| feed.id_at(i)).collect();
    feed.take_changes();
    assert!(!feed.resumed(&Resumed {
        position: position(50),
        replayed: 0,
        gap: true,
    }));
    let mut again = one_turn();
    again.push(user("u2", "more"));
    feed.open(page(again, None, Some(50)));
    let now: Vec<_> = (0..feed.len()).filter_map(|i| feed.id_at(i)).collect();
    assert_eq!(&now[..ids.len()], ids.as_slice());
    assert!(feed.is_expanded(2));
    let changes = feed.take_changes();
    assert_eq!(
        changes.diff.splices,
        [Splice {
            old: 5..5,
            new: 5..6
        }]
    );
}

// ---- streaming ------------------------------------------------------------

#[test]
fn streamed_text_grows_one_row_and_the_message_takes_it_over() {
    let mut feed = opened(vec![user("u1", "hi")]);
    feed.take_changes();
    live(&mut feed, [text_delta("Hel")]);
    let changes = feed.take_changes();
    assert_eq!(changes.inserted, 1);
    let id = feed.id_at(1);

    live(&mut feed, [text_delta("lo"), text_delta(" there")]);
    assert_eq!(
        feed.entry(1),
        Some(EntryView::AgentText {
            text: "Hello there",
            streaming: true
        })
    );
    let changes = feed.take_changes();
    assert!(changes.diff.splices.is_empty(), "growing is not a splice");
    assert_eq!(changes.diff.updated, [1]);
    assert_eq!(
        changes.follow_inputs(feed.len(), None),
        [FollowInput::TailGrew]
    );

    live(&mut feed, [answer("a1", "Hello there")]);
    assert_eq!(feed.id_at(1), id, "the message keeps the streamed row");
    assert_eq!(
        feed.entry(1),
        Some(EntryView::AgentText {
            text: "Hello there",
            streaming: false
        })
    );
    let changes = feed.take_changes();
    assert!(changes.diff.splices.is_empty());
    assert_eq!(changes.diff.updated, [1]);
}

#[test]
fn pieces_between_two_frames_cost_one_repaint() {
    let mut feed = opened(vec![user("u1", "hi")]);
    live(&mut feed, [text_delta("a")]);
    feed.take_changes();
    for _ in 0..50 {
        live(&mut feed, [text_delta("b")]);
    }
    assert!(feed.has_changes());
    let changes = feed.take_changes();
    assert_eq!(changes.diff.updated, [1]);
    assert!(!feed.has_changes());
    assert!(feed.take_changes().is_empty());
}

#[test]
fn reasoning_is_open_while_it_streams_and_closes_after() {
    let mut feed = opened(vec![user("u1", "hi")]);
    live(&mut feed, [thinking_delta("hmm")]);
    assert!(feed.is_expanded(1));
    live(&mut feed, [thought("a1", "hmm")]);
    assert!(!feed.is_expanded(1));
}

#[test]
fn reasoning_closes_as_soon_as_the_next_block_streams() {
    let mut feed = opened(vec![user("u1", "hi")]);
    live(&mut feed, [thinking_delta("hmm")]);
    feed.take_changes();
    live(&mut feed, [text_delta("so")]);
    assert!(!feed.is_expanded(1));
    let changes = feed.take_changes();
    assert!(
        changes.diff.updated.contains(&1),
        "the reasoning row repaints"
    );
}

#[test]
fn what_the_user_chose_wins_over_the_default() {
    let mut feed = opened(vec![user("u1", "hi")]);
    live(&mut feed, [thinking_delta("hmm")]);
    feed.toggle(1);
    assert!(!feed.is_expanded(1));
    live(&mut feed, [thought("a1", "hmm")]);
    feed.toggle(1);
    assert!(
        feed.is_expanded(1),
        "the id survived the message taking over"
    );
}

#[test]
fn a_streamed_call_becomes_its_card() {
    let mut feed = opened(vec![user("u1", "hi")]);
    live(
        &mut feed,
        [
            started("t1", "Edit"),
            input_delta("{\"file_path\":"),
            input_delta("\"/tmp/demo/a.rs\"}"),
        ],
    );
    let Some(EntryView::Tool(card)) = feed.entry(1) else {
        panic!("row 1 is not a card");
    };
    assert!(card.streaming);
    assert_eq!(card.name, Some("Edit"));
    assert_eq!(
        card.partial_input,
        Some("{\"file_path\":\"/tmp/demo/a.rs\"}")
    );
    let id = feed.id_at(1);
    live(
        &mut feed,
        [
            call(
                "a1",
                "t1",
                "Edit",
                json!({ "file_path": "/tmp/demo/a.rs", "old_string": "a", "new_string": "b" }),
            ),
            result("t1", "ok", false),
        ],
    );
    assert_eq!(feed.id_at(1), id);
    let Some(EntryView::Tool(card)) = feed.entry(1) else {
        panic!("row 1 is not a card");
    };
    assert!(!card.streaming && card.input.is_some() && card.result.is_some());
    assert_eq!(
        card.summary().detail,
        Some(Detail::Changed {
            added: 1,
            removed: 1
        })
    );
}

#[test]
fn the_turn_end_drops_pieces_no_message_finished() {
    let mut feed = opened(vec![user("u1", "hi")]);
    live(
        &mut feed,
        [text_delta("half an ans"), started("t9", "Bash")],
    );
    assert_eq!(feed.len(), 3);
    live(&mut feed, [turn_end(Some("e1"))]);
    assert_eq!(kinds(&feed), ["user", "end"]);
    assert_eq!(
        rows(&feed, false),
        rows(&opened(vec![user("u1", "hi"), turn_end(Some("e1"))]), false)
    );
}

#[test]
fn a_call_that_arrives_after_its_result_is_put_back_in_order() {
    let mut feed = opened(vec![user("u1", "hi"), result("t1", "ok", false)]);
    live(
        &mut feed,
        [call(
            "a1",
            "t1",
            "Read",
            json!({ "file_path": "/tmp/demo/z" }),
        )],
    );
    assert_eq!(kinds(&feed), ["user", "tool:t1"]);
    let Some(EntryView::Tool(card)) = feed.entry(1) else {
        panic!("row 1 is not a card");
    };
    assert!(card.input.is_some() && card.result.is_some());
}

// ---- reading position and memory ------------------------------------------

#[test]
fn the_anchor_points_at_the_same_row_after_a_page_on_top() {
    let mut turns: Vec<AgentEvent> = Vec::new();
    for n in 0..5 {
        turns.push(user(&format!("u{n}"), "q"));
        turns.push(answer(&format!("a{n}"), "a"));
    }
    let mut feed = Feed::new();
    feed.open(page(turns[4..].to_vec(), Some("4"), Some(0)));
    let anchor = feed.anchor_at(2, 31.5);
    let Some(anchor) = anchor else {
        panic!("no anchor");
    };
    let key = key_text(&feed, 2);
    feed.prepend(page(turns[..4].to_vec(), None, None));
    let located = feed.locate(&anchor);
    assert_eq!(located, Some((6, 31.5)));
    assert_eq!(key_text(&feed, 6), key);
}

#[test]
fn an_anchor_on_a_renamed_keyless_row_falls_back_to_the_next_keyed_one() {
    let mut feed = Feed::new();
    feed.open(page(
        vec![AgentEvent::ContextCompacted, user("u2", "b")],
        Some("c"),
        Some(0),
    ));
    let Some(anchor) = feed.anchor_at(0, 12.0) else {
        panic!("no anchor");
    };
    assert_eq!(anchor.fallback, feed.id_at(1));
    feed.prepend(page(vec![user("u1", "a")], None, None));
    // The marker now hangs after `u1`: another key, another id.
    assert_eq!(feed.locate(&anchor), Some((2, 0.0)));
}

#[test]
fn opening_then_reading_then_history_keeps_what_the_user_reads() {
    // codex #35431 and claude-code #108707 together: open at the end, scroll
    // up, history loads above; the same row stays at the same offset.
    let mut turns: Vec<AgentEvent> = Vec::new();
    for n in 0..30 {
        turns.push(user(&format!("u{n}"), "q"));
        turns.push(answer(&format!("a{n}"), "a"));
    }
    let mut feed = Feed::new();
    feed.open(page(turns[40..].to_vec(), Some("40"), Some(0)));
    let changes = feed.take_changes();
    let (state, out) = run(Follow::default(), [FollowInput::Opened]);
    assert_eq!(out.scroll, Scroll::ToEnd);
    assert!(changes.follow_inputs(feed.len(), None).is_empty());

    let Some(anchor) = feed.anchor_at(3, 8.0) else {
        panic!("no anchor");
    };
    let (state, _) = transition(
        state,
        FollowInput::UserScrolled {
            at_end: false,
            anchor,
        },
    );
    assert!(feed.residency(3..10).load_older);
    let Some(cursor) = feed.begin_older() else {
        panic!("no cursor");
    };
    assert_eq!(cursor, "40");
    assert_eq!(feed.begin_older(), None, "one page at a time");
    feed.prepend(page(turns[..40].to_vec(), None, None));
    let changes = feed.take_changes();
    let first = feed.locate(&anchor).map(|(row, _)| row);
    let (_, out) = run(state, changes.follow_inputs(feed.len(), first));
    assert_eq!(out.scroll, Scroll::ToAnchor(anchor));
    assert_eq!(feed.locate(&anchor), Some((43, 8.0)));
    assert!(!feed.residency(43..50).load_older, "the start is reached");
}

#[test]
fn new_rows_while_reading_raise_the_counter_only() {
    let mut feed = opened(vec![
        user("u1", "q"),
        answer("a1", "a"),
        turn_end(Some("e1")),
    ]);
    feed.take_changes();
    let Some(anchor) = feed.anchor_at(0, 0.0) else {
        panic!("no anchor");
    };
    let (state, _) = transition(
        Follow::Following,
        FollowInput::UserScrolled {
            at_end: false,
            anchor,
        },
    );
    live(&mut feed, [user("u2", "next"), text_delta("x")]);
    let changes = feed.take_changes();
    let (_, out) = run(state, changes.follow_inputs(feed.len(), Some(0)));
    assert_eq!(out.scroll, Scroll::Stay);
    assert_eq!(out.jump_button, Some(2));
}

#[test]
fn a_row_growing_above_the_view_brings_the_view_back_to_its_anchor() {
    let mut feed = opened(vec![user("u1", "q"), answer("a1", "a"), user("u2", "b")]);
    feed.take_changes();
    let Some(anchor) = feed.anchor_at(2, 4.0) else {
        panic!("no anchor");
    };
    let (state, _) = transition(
        Follow::Following,
        FollowInput::UserScrolled {
            at_end: false,
            anchor,
        },
    );
    feed.toggle(1);
    let changes = feed.take_changes();
    let first = feed.locate(&anchor).map(|(row, _)| row);
    let (_, out) = run(state, changes.follow_inputs(feed.len(), first));
    assert_eq!(out.scroll, Scroll::ToAnchor(anchor));
}

#[test]
fn residency_keeps_a_wider_band_than_it_warms() {
    let turns: Vec<AgentEvent> = (0..200).map(|n| user(&format!("u{n}"), "q")).collect();
    let feed = opened(turns);
    let band = feed.residency(100..110);
    assert_eq!(band.warm, 90..120);
    assert_eq!(band.keep, 70..140);
    assert!(!band.load_older);
    let edge = feed.residency(0..5);
    assert_eq!(edge.warm, 0..15);
    assert_eq!(feed.residency(195..400).warm, 185..200);
}

// ---- random sessions ---------------------------------------------------------

/// A synthetic session: the live stream in order.
fn session(rng: &mut fastrand::Rng, turns: usize) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    let mut n = 0;
    let mut next = |prefix: &str| {
        n += 1;
        format!("{prefix}{n}")
    };
    for _ in 0..turns {
        events.push(user(&next("u"), &format!("question {}", rng.u32(..100))));
        if rng.bool() {
            events.push(thinking_delta("pondering "));
            events.push(thinking_delta("more"));
            events.push(thought(&next("a"), "pondering more"));
        }
        for _ in 0..rng.usize(0..3) {
            let group: Vec<(String, &str)> = (0..rng.usize(1..4))
                .map(|_| {
                    let name = ["Read", "Bash", "Task", "Grep"][rng.usize(..4)];
                    (next("t"), name)
                })
                .collect();
            for (tool, name) in &group {
                events.push(started(tool, name));
                events.push(input_delta("{\"command\":\"ls\"}"));
                events.push(call(&next("a"), tool, name, json!({ "command": "ls" })));
            }
            for (tool, name) in &group {
                if *name == "Task" {
                    for _ in 0..rng.usize(0..3) {
                        events.push(sub_call(&next("s"), tool, &next("x")));
                    }
                }
            }
            let mut order: Vec<usize> = (0..group.len()).collect();
            rng.shuffle(&mut order);
            for at in order {
                let (tool, _) = &group[at];
                events.push(result(
                    tool,
                    &format!("out {}", rng.u32(..9)),
                    rng.u8(..10) == 0,
                ));
            }
        }
        if rng.u8(..8) == 0 {
            events.push(AgentEvent::ContextCompacted);
        }
        events.push(text_delta("the "));
        events.push(text_delta("answer"));
        let id = next("a");
        if rng.u8(..10) == 0 {
            events.push(message(
                None,
                vec![ContentBlock::Text {
                    text: "the answer".to_owned(),
                }],
                None,
            ));
        } else {
            events.push(answer(&id, "the answer"));
        }
        events.push(AgentEvent::Status {
            status: "idle".to_owned(),
        });
        let end = next("e");
        events.push(turn_end((rng.u8(..6) != 0).then_some(end.as_str())));
    }
    events
}

/// The transcript as the engine would serve it once `published` events
/// went out: every finished item among them, and sometimes the next one too
/// (the agent wrote its file before the event left).
struct World {
    events: Vec<AgentEvent>,
}

impl World {
    fn file(&self, published: usize, early: bool) -> Vec<AgentEvent> {
        let mut file: Vec<AgentEvent> = self.events[..published]
            .iter()
            .filter(|e| e.is_feed_item())
            .cloned()
            .collect();
        if early
            && let Some(next) = self.events.get(published)
            && next.is_feed_item()
            && next.item_key().is_some()
        {
            file.push(next.clone());
        }
        file
    }

    fn newest(&self, published: usize, early: bool, size: usize) -> TranscriptPage {
        let file = self.file(published, early);
        let start = file.len().saturating_sub(size);
        page(
            file[start..].to_vec(),
            (start > 0).then(|| start.to_string()).as_deref(),
            Some(published as u64),
        )
    }

    fn older(&self, cursor: &str, size: usize) -> TranscriptPage {
        let file = self.file(self.events.len(), false);
        let end: usize = cursor.parse().unwrap_or(0);
        let start = end.saturating_sub(size);
        page(
            file[start..end].to_vec(),
            (start > 0).then(|| start.to_string()).as_deref(),
            None,
        )
    }
}

/// Takes the changes and checks them against a copy of the rows the view
/// would hold: applying the splices and repaints gives exactly the rows now.
fn check_changes(feed: &mut Feed, view: &mut Vec<String>, context: &str) {
    let now = rows(feed, true);
    let changes = feed.take_changes();
    changes.diff.apply(view, &now);
    assert_eq!(*view, now, "{context}: {changes:?}");
}

#[test]
fn random_sessions_match_a_build_of_everything_in_order() {
    for seed in 0..150 {
        let mut rng = fastrand::Rng::with_seed(seed);
        let world = World {
            events: {
                let turns = rng.usize(1..12);
                session(&mut rng, turns)
            },
        };
        let total = world.events.len();
        let page_size = rng.usize(1..8);
        let mut published = rng.usize(0..=total);
        let mut feed = Feed::new();
        feed.open(world.newest(published, rng.bool(), page_size));
        let mut view = Vec::new();
        let mut chosen: HashMap<String, bool> = HashMap::new();
        let mut anchors: Vec<(Anchor, String)> = Vec::new();
        let context = |step: usize| format!("seed {seed} step {step}");

        let mut step = 0;
        while published < total || feed.older_cursor().is_some() {
            step += 1;
            assert!(
                step < 10_000,
                "{}: no progress, published {published}/{total}, cursor {:?}, loading {}",
                context(step),
                feed.older_cursor(),
                feed.loading_older
            );
            match rng.u8(..20) {
                0..=10 if published < total => {
                    published += 1;
                    feed.apply(
                        Some(published as u64),
                        None,
                        world.events[published - 1].clone(),
                    );
                }
                11 if published > 0 => {
                    // A reconnect replays an event already applied.
                    let again = rng.usize(..published);
                    let applied =
                        feed.apply(Some(again as u64 + 1), None, world.events[again].clone());
                    assert_eq!(applied, Applied::Stale, "{}", context(step));
                }
                12 | 13 => {
                    if let Some(cursor) = feed.begin_older() {
                        feed.prepend(world.older(&cursor, page_size));
                    }
                }
                14 if published < total => {
                    // `gap`: start over from the newest page.
                    feed.open(world.newest(published, rng.bool(), page_size));
                }
                15 | 16 if !feed.is_empty() => {
                    let at = rng.usize(..feed.len());
                    feed.toggle(at);
                    chosen.insert(key_text(&feed, at), feed.is_expanded(at));
                }
                17 if !feed.is_empty() => {
                    let at = rng.usize(..feed.len());
                    if let Some(anchor) = feed.anchor_at(at, 5.0) {
                        anchors.push((anchor, key_text(&feed, at)));
                    }
                }
                _ => check_changes(&mut feed, &mut view, &context(step)),
            }
        }
        check_changes(&mut feed, &mut view, &context(step));

        let reference = opened(world.file(total, false));
        assert_eq!(
            rows(&feed, false),
            rows(&reference, false),
            "{}",
            context(step)
        );
        let keys: Vec<String> = (0..feed.len()).map(|i| key_text(&feed, i)).collect();
        let mut unique = keys.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), keys.len(), "{}: a row twice", context(step));

        for (key, open) in &chosen {
            if let Some(at) = keys.iter().position(|k| k == key)
                && !key.starts_with("live")
            {
                assert_eq!(
                    feed.is_expanded(at),
                    *open,
                    "{}: expansion of {key}",
                    context(step)
                );
            }
        }
        for (anchor, key) in &anchors {
            if let Some(at) = keys.iter().position(|k| k == key)
                && !key.starts_with("live")
                && !key.starts_with("after(start)")
            {
                assert_eq!(
                    feed.locate(anchor),
                    Some((at, 5.0)),
                    "{}: anchor on {key}",
                    context(step)
                );
            }
        }
    }
}

#[test]
fn random_sessions_opened_at_any_point_lose_and_repeat_nothing() {
    for seed in 0..40 {
        let mut rng = fastrand::Rng::with_seed(1_000 + seed);
        let world = World {
            events: session(&mut rng, 4),
        };
        let total = world.events.len();
        let reference = rows(&opened(world.file(total, false)), false);
        for open in 0..=total {
            let mut feed = Feed::new();
            feed.open(world.newest(open, open % 2 == 0, 3));
            for (index, event) in world.events.iter().enumerate().skip(open) {
                feed.apply(Some(index as u64 + 1), None, event.clone());
            }
            while let Some(cursor) = feed.begin_older() {
                feed.prepend(world.older(&cursor, 3));
            }
            assert_eq!(rows(&feed, false), reference, "seed {seed} open {open}");
        }
    }
}

// ---- measurements -------------------------------------------------------------

/// A long synthetic session: `turns` turns of a question, an answer and
/// three tool calls with results: `turns * 10` items.
fn long_session(prefix: &str, turns: usize) -> Vec<FeedItem> {
    let mut rng = fastrand::Rng::with_seed(42);
    let words = ["alpha", "beta", "gamma", "delta", "omega", "sigma", "kappa"];
    let mut text = |len: usize| {
        let mut out = String::with_capacity(len + 8);
        while out.len() < len {
            out.push_str(words[rng.usize(..words.len())]);
            out.push(' ');
        }
        out
    };
    let mut events = Vec::new();
    for n in 0..turns {
        events.push(user(&format!("{prefix}u{n}"), &text(200)));
        events.push(thought(&format!("{prefix}h{n}"), &text(300)));
        for k in 0..3 {
            let tool = format!("{prefix}t{n}-{k}");
            events.push(call(
                &format!("{prefix}c{n}-{k}"),
                &tool,
                "Read",
                json!({ "file_path": format!("/tmp/demo/file{k}.rs") }),
            ));
            events.push(result(&tool, &text(1_500), false));
        }
        events.push(answer(&format!("{prefix}a{n}"), &text(800)));
        events.push(turn_end(Some(&format!("{prefix}e{n}"))));
    }
    items(events)
}

fn private_bytes() -> u64 {
    navak_win::process::memory_of(navak_win::process::current_pid())
        .map(|m| m.private_bytes)
        .unwrap_or(0)
}

fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000.0
}

fn measure(turns: usize) {
    let memory_before = private_bytes();
    let all = long_session("", turns);
    let count = all.len();
    let pages: Vec<TranscriptPage> = {
        let mut pages = Vec::new();
        let mut end = count;
        while end > 0 {
            let start = end.saturating_sub(200);
            pages.push(TranscriptPage {
                items: all[start..end].to_vec(),
                next_cursor: (start > 0).then(|| start.to_string()),
                live: None,
            });
            end = start;
        }
        pages
    };
    drop(all);
    let mut pages = pages.into_iter();

    let started = Instant::now();
    let mut feed = Feed::new();
    if let Some(first) = pages.next() {
        feed.open(first);
    }
    feed.take_changes();
    let mut worst_page = Duration::ZERO;
    for page in pages {
        let at = Instant::now();
        feed.prepend(page);
        feed.take_changes();
        worst_page = worst_page.max(at.elapsed());
    }
    let built = started.elapsed();
    let memory_after = private_bytes();

    // One more page on top of the whole session, the worst case.
    let mut on_top = Feed::new();
    on_top.open(TranscriptPage {
        items: long_session("", turns),
        next_cursor: Some("x".to_owned()),
        live: None,
    });
    on_top.take_changes();
    let at = Instant::now();
    on_top.prepend(TranscriptPage {
        items: long_session("old-", 20),
        next_cursor: None,
        live: None,
    });
    let changes = on_top.take_changes();
    let page_on_top = at.elapsed();
    drop(on_top);
    // The joining rules alone, for comparison: their part of a page on top.
    let mut state = FeedState::from_page(TranscriptPage {
        items: long_session("", turns),
        next_cursor: Some("x".to_owned()),
        live: None,
    });
    let at = Instant::now();
    state.prepend_page(TranscriptPage {
        items: long_session("old-", 20),
        next_cursor: None,
        live: None,
    });
    let state_on_top = at.elapsed();
    drop(state);

    // A growing answer at the end: one piece, then the view takes it.
    live(&mut feed, [user("live-u", "go"), text_delta("start ")]);
    feed.take_changes();
    let rounds = 2_000;
    let at = Instant::now();
    for _ in 0..rounds {
        live(&mut feed, [text_delta("word ")]);
    }
    let apply_only = at.elapsed() / rounds;
    let at = Instant::now();
    for _ in 0..rounds {
        live(&mut feed, [text_delta("word ")]);
        feed.take_changes();
    }
    let with_changes = at.elapsed() / rounds;

    println!(
        "feed of {count} items, {} rows: built from pages of 200 in {:.1} ms, worst page {:.2} ms; \
         one page on top of all rows {:.2} ms ({} splices; FeedState alone {:.2} ms); \
         a text piece {:.4} ms, with take_changes {:.4} ms; \
         memory of the feed with its items (private bytes) {:.1} MB",
        feed.len(),
        millis(built),
        millis(worst_page),
        millis(page_on_top),
        changes.diff.splices.len(),
        millis(state_on_top),
        millis(apply_only),
        millis(with_changes),
        memory_after.saturating_sub(memory_before) as f64 / 1_048_576.0,
    );
}

/// `cargo test -p navak-app --release --lib feed::tests::measure_ -- --ignored --nocapture --test-threads 1`
#[test]
#[ignore = "measurement; run in release by hand"]
fn measure_ten_thousand_items() {
    measure(1_000);
}

#[test]
#[ignore = "measurement; run in release by hand"]
fn measure_fifty_thousand_items() {
    measure(5_000);
}

/// One streaming frame on a feed of `rows` rows: a text piece on the live
/// row and the changes the view takes for it. Prints the mean and the 99th
/// percentile over 500 frames.
fn measure_stream_frame(rows: usize) {
    let all: Vec<AgentEvent> = (0..rows).map(|n| user(&format!("u{n}"), "x")).collect();
    let mut feed = Feed::new();
    feed.open(page(all, Some("older"), Some(0)));
    feed.take_changes();
    live(&mut feed, [text_delta("start")]);
    feed.take_changes();
    let mut frames: Vec<Duration> = (0..500)
        .map(|_| {
            let at = Instant::now();
            live(&mut feed, [text_delta(" more")]);
            let changes = feed.take_changes();
            let spent = at.elapsed();
            assert_eq!(changes.diff.updated, vec![rows]);
            spent
        })
        .collect();
    frames.sort();
    let mean = frames.iter().sum::<Duration>() / 500;
    let p99 = frames.get(494).copied().unwrap_or_default();
    println!(
        "STREAM_FRAME rows={rows} mean_us={:.1} p99_us={:.1}",
        mean.as_secs_f64() * 1e6,
        p99.as_secs_f64() * 1e6
    );
}

/// `cargo test -p navak-app --release --lib feed::tests::measure_stream -- --ignored --nocapture --test-threads 1`
#[test]
#[ignore = "measurement; run in release by hand"]
fn measure_stream_frame_on_ten_thousand_rows() {
    measure_stream_frame(10_000);
}

#[test]
#[ignore = "measurement; run in release by hand"]
fn measure_stream_frame_on_fifty_thousand_rows() {
    measure_stream_frame(50_000);
}
