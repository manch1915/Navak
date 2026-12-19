//! The one-line summary of a collapsed tool card.
//!
//! Cards are collapsed by default (`docs/research/2026-12-03-chat-feed.md`,
//! decision 7), so the line has to say what happened without opening the
//! card: what kind of work, on what, and one number. The model gives the
//! parts; the view words them in the interface language.
//!
//! Rules by tool:
//! - read a file (`Read`, `NotebookRead`): file name; lines read, or the
//!   output size when the output was cut;
//! - edit (`Edit`, `MultiEdit`, `NotebookEdit`): file name; lines added and
//!   removed, counted after dropping the lines both sides share at the start
//!   and the end;
//! - write (`Write`): file name; lines written;
//! - command (`Bash`, `PowerShell`): its `description`, else the first line
//!   of the command; lines of output;
//! - search (`Grep`, `Glob`, `WebSearch`): the pattern or query; matches,
//!   from the tool's `Found N …` line or the number of output lines;
//! - fetch (`WebFetch`): the host of the address;
//! - sub-agent (`Task`, `Agent`): its description; tool calls it made;
//! - plan (`TodoWrite`): number of items;
//! - an MCP tool (`mcp__server__tool`) and anything else: the first short
//!   string argument.
//!
//! A subject is one line of at most [`SUBJECT_CHARS`] characters.
//!
//! The rules above go by Claude Code's tool names. Since protocol 1.15 a
//! call carries the agent-neutral kind and shared arguments, and
//! [`summarize_by_kind`] decides by those, so a Codex command reads like a
//! Claude Code one; a call without a kind (an older engine, older history)
//! and a call of kind `other` keep the rules by name.

use navak_core::event::{ToolInput, ToolKind as AgentKind};
use serde_json::Value;

use super::entry::ToolOutcome;

/// Longest subject, in characters; longer ones end with `…`.
pub const SUBJECT_CHARS: usize = 80;

/// The kind of work a tool did, which the view turns into a verb and icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    /// Read a file.
    Read,
    /// Changed part of a file.
    Edit,
    /// Wrote a whole file.
    Write,
    /// Ran a command.
    Command,
    /// Searched files or the web.
    Search,
    /// Fetched a web page.
    Fetch,
    /// Started a sub-agent.
    Subagent,
    /// Updated the plan.
    Todo,
    /// A tool of an MCP server.
    Mcp,
    /// Any other tool; the card shows its name.
    Other,
}

/// The number a summary ends with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    /// Lines read, written or printed.
    Lines(usize),
    /// Lines added and removed by an edit.
    Changed {
        /// Lines added.
        added: usize,
        /// Lines removed.
        removed: usize,
    },
    /// Files or lines a search found.
    Matches(usize),
    /// Tool calls a sub-agent made.
    Steps(u32),
    /// Items of a plan.
    Items(usize),
    /// Size of an output too long to count, in bytes.
    Bytes(u64),
    /// Files one change touched, when more than one.
    Files(u32),
}

/// The parts of a collapsed card's line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSummary {
    /// What kind of work.
    pub kind: ToolKind,
    /// On what: a file name, a command, a pattern; may be empty.
    pub subject: String,
    /// One number, when there is a meaningful one.
    pub detail: Option<Detail>,
}

/// Builds the summary of a call of tool `name`.
///
/// `input` is absent while the call streams; `result` until it arrives.
pub fn summarize(
    name: &str,
    input: Option<&Value>,
    result: Option<&ToolOutcome<'_>>,
    sub_steps: u32,
) -> ToolSummary {
    let text = |field: &str| input.and_then(|i| i.get(field)).and_then(Value::as_str);
    let ok_output = result.filter(|r| !r.is_error);
    let output_lines = || {
        ok_output.map(|r| match r.truncated {
            Some(cut) => Detail::Bytes(cut.total_bytes),
            None => Detail::Lines(r.content.lines().count()),
        })
    };
    let (kind, subject, detail) = match name {
        "Read" | "NotebookRead" => (
            ToolKind::Read,
            file_name(text("file_path").or_else(|| text("notebook_path"))),
            output_lines(),
        ),
        "Edit" | "MultiEdit" | "NotebookEdit" => (
            ToolKind::Edit,
            file_name(text("file_path").or_else(|| text("notebook_path"))),
            input.map(edit_size),
        ),
        "Write" => (
            ToolKind::Write,
            file_name(text("file_path")),
            text("content").map(|c| Detail::Lines(c.lines().count())),
        ),
        "Bash" | "PowerShell" => (
            ToolKind::Command,
            one_line(text("description").or_else(|| text("command"))),
            output_lines(),
        ),
        "Grep" | "Glob" | "WebSearch" => (
            ToolKind::Search,
            one_line(text("pattern").or_else(|| text("query"))),
            ok_output.map(|r| Detail::Matches(matches(r.content))),
        ),
        "WebFetch" => (ToolKind::Fetch, one_line(text("url").map(host)), None),
        "Task" | "Agent" => (
            ToolKind::Subagent,
            one_line(text("description").or_else(|| text("subagent_type"))),
            (sub_steps > 0).then_some(Detail::Steps(sub_steps)),
        ),
        "TodoWrite" => (
            ToolKind::Todo,
            String::new(),
            input
                .and_then(|i| i.get("todos"))
                .and_then(Value::as_array)
                .map(|todos| Detail::Items(todos.len())),
        ),
        _ => (
            if name.starts_with("mcp__") {
                ToolKind::Mcp
            } else {
                ToolKind::Other
            },
            one_line(input.and_then(first_string)),
            None,
        ),
    };
    ToolSummary {
        kind,
        subject,
        detail,
    }
}

/// Builds the summary of a call the engine gave a kind (protocol 1.15).
///
/// The shared arguments in `canonical` come first; the agent's own `input`
/// fills what they lack (Claude Code's command `description`, an edit's
/// strings). Kind `other` falls back to [`summarize`] by `name`, which also
/// knows Claude Code's sub-agent.
pub fn summarize_by_kind(
    kind: AgentKind,
    canonical: Option<&ToolInput>,
    name: &str,
    input: Option<&Value>,
    result: Option<&ToolOutcome<'_>>,
    sub_steps: u32,
) -> ToolSummary {
    let text = |field: &str| input.and_then(|i| i.get(field)).and_then(Value::as_str);
    let shared =
        |field: fn(&ToolInput) -> &Option<String>| canonical.and_then(|c| field(c).as_deref());
    let ok_output = result.filter(|r| !r.is_error);
    let output_lines = || {
        ok_output.map(|r| match r.truncated {
            Some(cut) => Detail::Bytes(cut.total_bytes),
            None => Detail::Lines(r.content.lines().count()),
        })
    };
    let found = || ok_output.map(|r| Detail::Matches(matches(r.content)));
    let file = || {
        file_name(
            shared(|c| &c.file_path)
                .or_else(|| text("file_path"))
                .or_else(|| text("notebook_path")),
        )
    };
    let (kind, subject, detail) = match kind {
        AgentKind::Other => return summarize(name, input, result, sub_steps),
        AgentKind::Shell => (
            ToolKind::Command,
            one_line(
                text("description")
                    .or_else(|| shared(|c| &c.command))
                    .or_else(|| text("command")),
            ),
            output_lines(),
        ),
        AgentKind::Read => (ToolKind::Read, file(), output_lines()),
        AgentKind::Edit => {
            let files = canonical.and_then(|c| c.files).filter(|&n| n > 1);
            // A whole file written: content and no strings to replace.
            let written = text("content").filter(|_| {
                text("old_string").is_none() && input.is_some_and(|i| i.get("edits").is_none())
            });
            let detail = match (files, written) {
                (Some(n), _) => Some(Detail::Files(n)),
                (None, Some(content)) => Some(Detail::Lines(content.lines().count())),
                // A patch (Codex): its lines are counted once its diff is read.
                (None, None) if input.is_some_and(|i| i.get("changes").is_some()) => None,
                (None, None) => input.map(edit_size),
            };
            let kind = if written.is_some() {
                ToolKind::Write
            } else {
                ToolKind::Edit
            };
            (kind, file(), detail)
        }
        AgentKind::Search => (
            ToolKind::Search,
            one_line(
                shared(|c| &c.pattern)
                    .or_else(|| text("pattern"))
                    .or_else(|| shared(|c| &c.query))
                    .or_else(|| text("query")),
            ),
            found(),
        ),
        AgentKind::Web => match shared(|c| &c.url).or_else(|| text("url")) {
            Some(url) => (ToolKind::Fetch, one_line(Some(host(url))), None),
            None => (
                ToolKind::Search,
                one_line(shared(|c| &c.query).or_else(|| text("query"))),
                found(),
            ),
        },
        AgentKind::Mcp => {
            let subject = match (shared(|c| &c.server), shared(|c| &c.tool)) {
                (Some(server), Some(tool)) => one_line(Some(&format!("{server} \u{b7} {tool}"))),
                (Some(only), None) | (None, Some(only)) => one_line(Some(only)),
                (None, None) => one_line(input.and_then(first_string)),
            };
            (ToolKind::Mcp, subject, None)
        }
        AgentKind::Plan => match input.and_then(|i| i.get("todos")).and_then(Value::as_array) {
            Some(todos) => (
                ToolKind::Todo,
                String::new(),
                Some(Detail::Items(todos.len())),
            ),
            None => (ToolKind::Todo, one_line(input.and_then(first_string)), None),
        },
    };
    ToolSummary {
        kind,
        subject,
        detail,
    }
}

/// The last component of a path, either separator.
fn file_name(path: Option<&str>) -> String {
    one_line(path.map(|p| p.rsplit(['/', '\\']).next().unwrap_or(p)))
}

/// The host of an address, or the address when it has none.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// The first line, cut to [`SUBJECT_CHARS`] characters.
fn one_line(text: Option<&str>) -> String {
    let line = text
        .unwrap_or_default()
        .trim()
        .lines()
        .next()
        .unwrap_or_default();
    match line.char_indices().nth(SUBJECT_CHARS) {
        Some((cut, _)) => format!("{}…", line[..cut].trim_end()),
        None => line.to_owned(),
    }
}

/// The first string argument short enough to stand for the call.
fn first_string(input: &Value) -> Option<&str> {
    input
        .as_object()?
        .values()
        .filter_map(Value::as_str)
        .find(|s| !s.is_empty() && s.len() <= 4 * SUBJECT_CHARS)
}

/// Matches a search found: `Found N …` when the tool says so, else lines.
fn matches(output: &str) -> usize {
    let first = output.lines().next().unwrap_or_default();
    if let Some(count) = first
        .strip_prefix("Found ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
    {
        return count;
    }
    if first.starts_with("No ") {
        return 0;
    }
    output.lines().filter(|l| !l.trim().is_empty()).count()
}

/// Lines added and removed by an `Edit` (`old_string`/`new_string`) or a
/// `MultiEdit` (`edits` of those).
fn edit_size(input: &Value) -> Detail {
    fn pair(v: &Value) -> (&str, &str) {
        (
            v.get("old_string")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            v.get("new_string")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )
    }
    let (mut added, mut removed) = (0, 0);
    let mut count = |(old, new): (&str, &str)| {
        let (a, r) = changed_lines(old, new);
        added += a;
        removed += r;
    };
    match input.get("edits").and_then(Value::as_array) {
        Some(edits) => edits.iter().map(pair).for_each(&mut count),
        None => count(pair(input)),
    }
    Detail::Changed { added, removed }
}

/// Lines that differ between `old` and `new` once their common first and
/// last lines are dropped: cheap, and exact for the usual one-hunk edit.
fn changed_lines(old: &str, new: &str) -> (usize, usize) {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (new.len() - head - tail, old.len() - head - tail)
}

#[cfg(test)]
mod tests {
    use navak_core::event::Truncation;
    use serde_json::json;

    use super::*;

    fn ok(content: &str) -> ToolOutcome<'_> {
        ToolOutcome {
            content,
            is_error: false,
            truncated: None,
            images: &[],
        }
    }

    #[test]
    fn a_read_names_the_file_and_counts_its_lines() {
        let input = json!({ "file_path": "C:\\work\\demo\\src\\lib.rs" });
        let got = summarize("Read", Some(&input), Some(&ok("1\ta\n2\tb\n3\tc")), 0);
        assert_eq!(
            got,
            ToolSummary {
                kind: ToolKind::Read,
                subject: "lib.rs".to_owned(),
                detail: Some(Detail::Lines(3)),
            }
        );
    }

    #[test]
    fn a_cut_read_reports_bytes_instead_of_lines() {
        let input = json!({ "file_path": "/tmp/demo/big.log" });
        let mut out = ok("start…end");
        out.truncated = Some(Truncation {
            total_bytes: 90_000,
            head_bytes: 5,
        });
        let got = summarize("Read", Some(&input), Some(&out), 0);
        assert_eq!(got.detail, Some(Detail::Bytes(90_000)));
    }

    #[test]
    fn an_edit_counts_only_the_lines_that_differ() {
        let input = json!({
            "file_path": "/tmp/demo/a.rs",
            "old_string": "fn a() {\n    one();\n}\n",
            "new_string": "fn a() {\n    two();\n    three();\n}\n",
        });
        let got = summarize("Edit", Some(&input), None, 0);
        assert_eq!(
            got.detail,
            Some(Detail::Changed {
                added: 2,
                removed: 1
            })
        );
    }

    #[test]
    fn a_multi_edit_sums_its_edits() {
        let input = json!({
            "file_path": "/tmp/demo/a.rs",
            "edits": [
                { "old_string": "a", "new_string": "b" },
                { "old_string": "", "new_string": "x\ny" },
            ],
        });
        let got = summarize("MultiEdit", Some(&input), None, 0);
        assert_eq!(
            got.detail,
            Some(Detail::Changed {
                added: 3,
                removed: 1
            })
        );
    }

    #[test]
    fn a_command_prefers_its_description_and_counts_output_lines() {
        let input = json!({ "command": "cargo test --workspace", "description": "Run the tests" });
        let got = summarize("Bash", Some(&input), Some(&ok("a\nb")), 0);
        assert_eq!(got.subject, "Run the tests");
        assert_eq!(got.detail, Some(Detail::Lines(2)));
        let bare = json!({ "command": "echo one\necho two" });
        assert_eq!(summarize("Bash", Some(&bare), None, 0).subject, "echo one");
    }

    #[test]
    fn a_failed_command_has_no_count() {
        let input = json!({ "command": "false" });
        let mut out = ok("boom");
        out.is_error = true;
        assert_eq!(summarize("Bash", Some(&input), Some(&out), 0).detail, None);
    }

    #[test]
    fn a_search_reads_the_found_line() {
        let input = json!({ "pattern": "fn main" });
        let got = summarize(
            "Grep",
            Some(&input),
            Some(&ok("Found 4 files\na\nb\nc\nd")),
            0,
        );
        assert_eq!(got.detail, Some(Detail::Matches(4)));
        let none = summarize("Glob", Some(&input), Some(&ok("No files found")), 0);
        assert_eq!(none.detail, Some(Detail::Matches(0)));
        let plain = summarize("Grep", Some(&input), Some(&ok("a:1\n\nb:2\n")), 0);
        assert_eq!(plain.detail, Some(Detail::Matches(2)));
    }

    #[test]
    fn a_sub_agent_shows_its_description_and_steps() {
        let input = json!({ "description": "Look around", "prompt": "long text" });
        let got = summarize("Task", Some(&input), None, 7);
        assert_eq!(got.kind, ToolKind::Subagent);
        assert_eq!(got.subject, "Look around");
        assert_eq!(got.detail, Some(Detail::Steps(7)));
    }

    #[test]
    fn a_fetch_shows_only_the_host() {
        let input = json!({ "url": "https://example.com/a/b?c=d" });
        assert_eq!(
            summarize("WebFetch", Some(&input), None, 0).subject,
            "example.com"
        );
    }

    #[test]
    fn an_unknown_tool_shows_its_first_short_string() {
        let input = json!({ "query": "status of things", "limit": 3 });
        let got = summarize("mcp__demo__lookup", Some(&input), None, 0);
        assert_eq!(got.kind, ToolKind::Mcp);
        assert_eq!(got.subject, "status of things");
        assert_eq!(summarize("Mystery", None, None, 0).kind, ToolKind::Other);
    }

    #[test]
    fn a_long_subject_is_cut_on_a_character_boundary() {
        let long = "ж".repeat(200);
        let input = json!({ "command": long });
        let subject = summarize("Bash", Some(&input), None, 0).subject;
        assert_eq!(subject.chars().count(), SUBJECT_CHARS + 1);
        assert!(subject.ends_with('…'));
    }

    fn by_kind(
        kind: AgentKind,
        canonical: &ToolInput,
        name: &str,
        input: &Value,
        result: Option<&ToolOutcome<'_>>,
    ) -> ToolSummary {
        summarize_by_kind(kind, Some(canonical), name, Some(input), result, 0)
    }

    #[test]
    fn a_codex_command_reads_its_command_line_from_the_shared_input() {
        let shared = ToolInput {
            command: Some("dir /b\nsecond line".to_owned()),
            ..ToolInput::default()
        };
        let input = json!({ "command": "dir /b", "cwd": "C:\\w", "commandActions": [] });
        let got = by_kind(
            AgentKind::Shell,
            &shared,
            "commandExecution",
            &input,
            Some(&ok("a\nb\nc")),
        );
        assert_eq!(
            got,
            ToolSummary {
                kind: ToolKind::Command,
                subject: "dir /b".to_owned(),
                detail: Some(Detail::Lines(3)),
            }
        );
    }

    #[test]
    fn a_claude_command_by_kind_keeps_its_description() {
        let shared = ToolInput {
            command: Some("cargo test".to_owned()),
            ..ToolInput::default()
        };
        let input = json!({ "command": "cargo test", "description": "Run the tests" });
        let got = by_kind(AgentKind::Shell, &shared, "Bash", &input, Some(&ok("a")));
        assert_eq!(got.kind, ToolKind::Command);
        assert_eq!(got.subject, "Run the tests");
        assert_eq!(got.detail, Some(Detail::Lines(1)));
    }

    #[test]
    fn a_codex_patch_names_its_first_file_and_counts_the_files() {
        let shared = ToolInput {
            file_path: Some("C:\\w\\src\\a.rs".to_owned()),
            files: Some(3),
            ..ToolInput::default()
        };
        let input = json!({ "changes": [{ "path": "C:\\w\\src\\a.rs" }, {}, {}] });
        let got = by_kind(AgentKind::Edit, &shared, "fileChange", &input, None);
        assert_eq!(
            got,
            ToolSummary {
                kind: ToolKind::Edit,
                subject: "a.rs".to_owned(),
                detail: Some(Detail::Files(3)),
            }
        );
        let one = ToolInput {
            file_path: Some("/w/b.rs".to_owned()),
            ..ToolInput::default()
        };
        let single = json!({ "changes": [{ "path": "/w/b.rs", "diff": "@@" }] });
        let got = by_kind(AgentKind::Edit, &one, "fileChange", &single, None);
        assert_eq!((got.subject.as_str(), got.detail), ("b.rs", None));
    }

    #[test]
    fn a_claude_edit_and_write_by_kind_count_their_lines() {
        let shared = ToolInput {
            file_path: Some("/tmp/demo/a.rs".to_owned()),
            ..ToolInput::default()
        };
        let edit = json!({
            "file_path": "/tmp/demo/a.rs",
            "old_string": "one\n",
            "new_string": "two\nthree\n",
        });
        let got = by_kind(AgentKind::Edit, &shared, "Edit", &edit, None);
        assert_eq!(got.kind, ToolKind::Edit);
        assert_eq!(
            got.detail,
            Some(Detail::Changed {
                added: 2,
                removed: 1
            })
        );
        let write = json!({ "file_path": "/tmp/demo/a.rs", "content": "a\nb\nc\n" });
        let got = by_kind(AgentKind::Edit, &shared, "Write", &write, None);
        assert_eq!(
            (got.kind, got.subject.as_str(), got.detail),
            (ToolKind::Write, "a.rs", Some(Detail::Lines(3)))
        );
    }

    #[test]
    fn an_mcp_call_by_kind_names_its_server_and_tool_for_either_agent() {
        let shared = ToolInput {
            server: Some("docs".to_owned()),
            tool: Some("search".to_owned()),
            ..ToolInput::default()
        };
        // Both agents name the call `mcp__<server>__<tool>`; the subject
        // comes from the shared input, not from the arguments.
        let args = json!({ "q": "x" });
        let got = by_kind(
            AgentKind::Mcp,
            &shared,
            "mcp__docs__search",
            &args,
            Some(&ok("found")),
        );
        assert_eq!(
            got,
            ToolSummary {
                kind: ToolKind::Mcp,
                subject: "docs \u{b7} search".to_owned(),
                detail: None,
            }
        );
    }

    #[test]
    fn search_web_and_read_by_kind_use_the_shared_input() {
        let pattern = ToolInput {
            pattern: Some("fn main".to_owned()),
            ..ToolInput::default()
        };
        let got = by_kind(
            AgentKind::Search,
            &pattern,
            "Grep",
            &json!({}),
            Some(&ok("Found 2 files\na\nb")),
        );
        assert_eq!(
            (got.kind, got.subject.as_str(), got.detail),
            (ToolKind::Search, "fn main", Some(Detail::Matches(2)))
        );
        let url = ToolInput {
            url: Some("https://example.com/a?b".to_owned()),
            ..ToolInput::default()
        };
        let got = by_kind(AgentKind::Web, &url, "WebFetch", &json!({}), None);
        assert_eq!(
            (got.kind, got.subject.as_str()),
            (ToolKind::Fetch, "example.com")
        );
        let query = ToolInput {
            query: Some("rust gpui".to_owned()),
            ..ToolInput::default()
        };
        let got = by_kind(AgentKind::Web, &query, "WebSearch", &json!({}), None);
        assert_eq!(
            (got.kind, got.subject.as_str()),
            (ToolKind::Search, "rust gpui")
        );
        let file = ToolInput {
            file_path: Some("C:\\w\\lib.rs".to_owned()),
            ..ToolInput::default()
        };
        let got = by_kind(
            AgentKind::Read,
            &file,
            "Read",
            &json!({}),
            Some(&ok("1\n2")),
        );
        assert_eq!(
            (got.kind, got.subject.as_str(), got.detail),
            (ToolKind::Read, "lib.rs", Some(Detail::Lines(2)))
        );
    }

    #[test]
    fn kind_other_and_a_missing_kind_keep_the_rules_by_name() {
        let input = json!({ "description": "Look around" });
        let got = summarize_by_kind(AgentKind::Other, None, "Task", Some(&input), None, 4);
        assert_eq!(got, summarize("Task", Some(&input), None, 4));
        assert_eq!(got.kind, ToolKind::Subagent);
        let plan = json!({ "todos": [{}, {}] });
        let got = summarize_by_kind(AgentKind::Plan, None, "TodoWrite", Some(&plan), None, 0);
        assert_eq!(got, summarize("TodoWrite", Some(&plan), None, 0));
    }

    #[test]
    fn a_plan_counts_its_items() {
        let input = json!({ "todos": [{}, {}, {}] });
        assert_eq!(
            summarize("TodoWrite", Some(&input), None, 0).detail,
            Some(Detail::Items(3))
        );
    }
}
