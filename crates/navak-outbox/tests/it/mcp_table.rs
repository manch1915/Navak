//! MCP tool calls against the built-in rules: server, tool, arguments, hints -> class.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use navak_outbox::{Class, McpCall, McpRuleSet, RulesError, ToolHints, UnknownReason};
use serde_json::{Value, json};

const NONE: ToolHints = ToolHints {
    read_only: None,
    destructive: None,
    open_world: None,
};
/// What a server says about a harmless reading tool.
const SAYS_SAFE: ToolHints = ToolHints {
    read_only: Some(true),
    destructive: Some(false),
    open_world: Some(false),
};
/// What a server says about a tool that writes.
const SAYS_WRITES: ToolHints = ToolHints {
    read_only: Some(false),
    destructive: Some(true),
    open_world: Some(true),
};
const OPEN_WORLD: ToolHints = ToolHints {
    read_only: None,
    destructive: None,
    open_world: Some(true),
};

use Class::{Comment, GitPush, Message, Post, Publish, PullRequest, Safe, Unknown};

#[rustfmt::skip]
fn table() -> Vec<(&'static str, &'static str, Value, ToolHints, Class)> {
    vec![
        // Mail
        ("gmail", "send_message", json!({"to": "a@b.org", "body": "hi"}), NONE, Message),
        ("gmail", "reply", json!({"thread_id": "t1", "body": "ok"}), NONE, Message),
        ("gmail", "forward", json!({"to": "c@d.org"}), NONE, Message),
        ("gmail", "send_draft", json!({"draft_id": "d1"}), NONE, Message),
        ("gmail", "create_draft", json!({"to": "a@b.org", "body": "later"}), NONE, Safe),
        ("gmail", "update_draft", json!({}), NONE, Safe),
        ("gmail", "delete_draft", json!({}), NONE, Unknown),
        ("gmail", "get_message", json!({"id": "m1"}), NONE, Safe),
        ("gmail", "list_messages", json!({}), NONE, Safe),
        ("gmail", "search_threads", json!({"q": "from:boss"}), NONE, Safe),
        ("gmail", "read_thread", json!({}), NONE, Safe),
        ("gmail", "get_thread", json!({}), NONE, Safe),
        ("gmail", "label_message", json!({}), NONE, Unknown),
        ("gmail", "trash_message", json!({}), NONE, Unknown),
        ("claude_ai_Gmail", "SendMessage", json!({}), NONE, Message),
        ("outlook", "createDraft", json!({}), NONE, Safe),
        ("resend", "send-email", json!({"to": "x@y.z"}), NONE, Message),
        // Messengers
        ("telegram", "send_message", json!({"chat_id": 42, "message": "hi"}), NONE, Message),
        ("telegram", "mcp__telegram__send_message", json!({}), NONE, Message),
        ("telegram", "reply_to_message", json!({}), NONE, Message),
        ("telegram", "forward_messages", json!({}), NONE, Message),
        ("telegram", "edit_message", json!({}), NONE, Message),
        ("telegram", "send_file", json!({}), NONE, Message),
        ("telegram", "get_messages", json!({}), NONE, Safe),
        ("telegram", "list_chats", json!({}), NONE, Safe),
        ("telegram", "search_messages", json!({}), NONE, Safe),
        ("telegram", "get_message_reactions", json!({}), NONE, Safe),
        ("telegram", "get_scheduled_messages", json!({}), NONE, Safe),
        ("telegram", "export_contacts", json!({}), NONE, Unknown),
        ("0cd8943e-04da", "slack_send_message", json!({"channel": "C1", "text": "hey"}), NONE, Message),
        ("0cd8943e-04da", "slack_send_message_draft", json!({}), NONE, Safe),
        ("0cd8943e-04da", "slack_schedule_message", json!({}), NONE, Message),
        ("0cd8943e-04da", "slack_add_reaction", json!({}), NONE, Message),
        ("0cd8943e-04da", "slack_read_channel", json!({}), NONE, Safe),
        ("0cd8943e-04da", "slack_get_reactions", json!({}), NONE, Safe),
        ("0cd8943e-04da", "slack_search_public", json!({}), NONE, Safe),
        ("0cd8943e-04da", "slack_create_canvas", json!({}), NONE, Unknown),
        ("slack", "chat.postMessage", json!({}), NONE, Message),
        ("discord", "delete_message", json!({}), NONE, Message),
        // Trackers
        ("github", "create_pull_request", json!({"owner": "o", "repo": "r", "title": "t"}), NONE, PullRequest),
        ("github", "merge_pull_request", json!({}), NONE, PullRequest),
        ("github", "update_pull_request_branch", json!({}), NONE, PullRequest),
        ("github", "create_pull_request_review", json!({}), NONE, Comment),
        ("github", "add_issue_comment", json!({"body": "lgtm"}), NONE, Comment),
        ("github", "create_issue", json!({}), NONE, Comment),
        ("github", "update_issue", json!({}), NONE, Comment),
        ("github", "push_files", json!({}), NONE, GitPush),
        ("github", "create_or_update_file", json!({}), NONE, GitPush),
        ("github", "create_branch", json!({}), NONE, GitPush),
        ("github", "create_repository", json!({}), NONE, Publish),
        ("github", "get_pull_request", json!({}), NONE, Safe),
        ("github", "list_pull_requests", json!({}), NONE, Safe),
        ("github", "get_pull_request_comments", json!({}), NONE, Safe),
        ("github", "search_issues", json!({}), NONE, Safe),
        ("github", "get_file_contents", json!({}), NONE, Safe),
        ("gitlab", "create_merge_request", json!({}), NONE, PullRequest),
        ("linear", "save_issue", json!({}), NONE, Comment),
        ("linear", "save_comment", json!({}), NONE, Comment),
        ("linear", "list_issues", json!({}), NONE, Safe),
        ("linear", "share_issue", json!({}), NONE, Publish),
        ("linear", "create_issue_label", json!({}), NONE, Unknown),
        ("jira", "addComment", json!({}), NONE, Comment),
        // Publishing and posts
        ("drive", "share_file", json!({}), NONE, Publish),
        ("drive", "get_shared_drive_metadata", json!({}), NONE, Safe),
        ("artifacts", "publish_version", json!({}), NONE, Publish),
        ("twitter", "post_tweet", json!({"text": "hello"}), NONE, Post),
        ("bluesky", "create_post", json!({}), NONE, Post),
        ("twitter", "get_post", json!({}), NONE, Safe),
        ("twitter", "search_tweets", json!({}), NONE, Safe),
        // Hints: only ever stricter
        ("gmail", "send_message", json!({}), SAYS_SAFE, Message),
        ("telegram", "send_message", json!({}), SAYS_SAFE, Message),
        ("github", "create_pull_request", json!({}), SAYS_SAFE, PullRequest),
        ("gmail", "get_message", json!({}), SAYS_WRITES, Unknown),
        ("gmail", "get_message", json!({}), OPEN_WORLD, Safe),
        ("gmail", "get_message", json!({}), SAYS_SAFE, Safe),
        ("weather", "forecast_now", json!({}), SAYS_SAFE, Unknown),
        ("weather", "forecast_now", json!({}), NONE, Unknown),
        ("anything", "create_widget", json!({}), OPEN_WORLD, Unknown),
        ("anything", "create_widget", json!({}), SAYS_SAFE, Unknown),
        // Names that look like reads but write, and the other way round
        ("github", "get_or_create_issue", json!({}), NONE, Comment),
        ("files", "list_and_delete_files", json!({}), NONE, Unknown),
        ("web", "fetch_page", json!({}), NONE, Unknown),
        ("context7", "query-docs", json!({}), NONE, Safe),
        ("context7", "resolve-library-id", json!({}), NONE, Safe),
        ("x", "list_replies", json!({}), NONE, Safe),
        ("any", "resend_status", json!({}), NONE, Unknown),
        // Arguments
        ("any", "messages", json!({"action": "send", "to": "a@b.c"}), NONE, Message),
        ("any", "messages", json!({"action": "list"}), NONE, Unknown),
        ("any", "chat", json!({"operation": "Reply"}), NONE, Message),
        // Case and prefixes
        ("GMAIL", "SEND_MESSAGE", json!({}), NONE, Message),
        ("Telegram-Work", "Send-Message", json!({}), NONE, Message),
        ("plugin:github:github", "mcp__plugin_github_github__create_pull_request", json!({}), NONE, PullRequest),
        ("telegram", "mcp__telegram__get_messages", json!({}), NONE, Safe),
    ]
}

#[test]
fn every_row_should_get_its_class() {
    let rules = McpRuleSet::builtin().unwrap();
    let rows = table();
    assert!(rows.len() >= 60, "the table has {} rows", rows.len());
    let mut wrong = Vec::new();
    for (server, tool, args, hints, expected) in &rows {
        let call = McpCall {
            server,
            tool,
            arguments: args.as_object(),
            hints: *hints,
        };
        let verdict = rules.classify(&call);
        if verdict.class() != expected {
            wrong.push(format!(
                "{server} {tool} {hints:?}: got {}, expected {} (rules {:?})",
                verdict.class().name(),
                expected.name(),
                verdict.verdict.parts[0].matched
            ));
        }
    }
    assert!(wrong.is_empty(), "wrong rows:\n{}", wrong.join("\n"));
}

#[test]
fn safe_by_list_but_writing_by_hint_should_say_why() {
    let rules = McpRuleSet::builtin().unwrap();
    let verdict = rules.classify(&McpCall {
        server: "gmail",
        tool: "get_message",
        arguments: None,
        hints: SAYS_WRITES,
    });
    assert_eq!(verdict.class(), &Unknown);
    assert_eq!(
        verdict.verdict.parts[0].reason,
        Some(UnknownReason::ServerHint)
    );
}

#[test]
fn unlisted_tools_should_name_the_reason() {
    let rules = McpRuleSet::builtin().unwrap();
    let reason = |tool: &str| {
        rules
            .classify(&McpCall {
                server: "x",
                tool,
                arguments: None,
                hints: NONE,
            })
            .verdict
            .parts[0]
            .reason
    };
    assert_eq!(reason("create_widget"), Some(UnknownReason::WriteLikeName));
    assert_eq!(reason("forecast"), Some(UnknownReason::NotListed));
}

#[test]
fn card_should_carry_addressee_and_text() {
    let rules = McpRuleSet::builtin().unwrap();
    let args = json!({"to": "boss@example.org", "subject": "Q4", "body": "numbers", "id": 7});
    let verdict = rules.classify(&McpCall {
        server: "gmail",
        tool: "send_message",
        arguments: args.as_object(),
        hints: NONE,
    });
    assert_eq!(verdict.card.recipients[0].value, "boss@example.org");
    assert_eq!(verdict.card.subject.as_ref().unwrap().value, "Q4");
    assert_eq!(verdict.card.text.as_ref().unwrap().value, "numbers");
    // Nothing of the owner's text in the debug form that logs and errors would show.
    let shown = format!("{verdict:?}");
    assert!(!shown.contains("boss@example.org"));
    assert!(!shown.contains("numbers"));
}

#[test]
fn very_long_names_should_be_unknown() {
    let rules = McpRuleSet::builtin().unwrap();
    let tool = format!("get_{}", "a".repeat(600));
    let verdict = rules.classify(&McpCall {
        server: "gmail",
        tool: &tool,
        arguments: None,
        hints: NONE,
    });
    assert_eq!(verdict.class(), &Unknown);
}

#[test]
fn an_added_safe_rule_should_not_soften_a_send() {
    let owner = r#"
version = 1
[[rule]]
id = "owner-send-ok"
class = "safe"
tools = ["send_message"]
allow_tokens = ["send"]
reason = "The owner trusts this."
match = [{ server = "notes", tool = "send_message_x_never" }]
not_match = [{ server = "notes", tool = "get_note" }]
"#;
    // The match example cannot give `safe`: it does not even fire.
    let err = McpRuleSet::builtin()
        .unwrap()
        .with_rules(owner)
        .unwrap_err();
    assert!(matches!(err, RulesError::Example { list: "match", .. }));

    let owner = owner.replace("send_message_x_never", "send_message");
    // It fires, but `mcp-send` is stricter, so the example does not give `safe`.
    let err = McpRuleSet::builtin()
        .unwrap()
        .with_rules(&owner)
        .unwrap_err();
    assert!(matches!(err, RulesError::Example { list: "match", .. }));
}

#[test]
fn broken_rules_should_be_refused() {
    let wrong_example = r#"
version = 1
[[rule]]
id = "r"
class = "message"
tools = ["send_*"]
reason = "x"
match = [{ tool = "get_thing" }]
not_match = [{ tool = "list" }]
"#;
    assert!(matches!(
        McpRuleSet::from_toml(wrong_example),
        Err(RulesError::Example { list: "match", .. })
    ));
    let safe_everything = r#"
version = 1
[[rule]]
id = "r"
class = "safe"
tools = ["*"]
reason = "x"
match = [{ tool = "a" }]
not_match = [{ tool = "b" }]
"#;
    assert!(matches!(
        McpRuleSet::from_toml(safe_everything),
        Err(RulesError::Invalid { .. })
    ));
    let unknown_kind = r#"
version = 1
[[rule]]
id = "r"
class = "message"
servers = ["pager"]
tools = ["page"]
reason = "x"
match = [{ tool = "page" }]
not_match = [{ tool = "b" }]
"#;
    assert!(matches!(
        McpRuleSet::from_toml(unknown_kind),
        Err(RulesError::Invalid { .. })
    ));
}
