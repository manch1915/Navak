//! Claude Code's tools in the agent-neutral vocabulary: the [`ToolKind`] of
//! a tool name and the [`ToolInput`] of its arguments.

use navak_core::event::{ToolInput, ToolKind};
use serde_json::Value;

/// The kind of the tool Claude Code calls `name`. MCP tools are named
/// `mcp__<server>__<tool>`; names this build does not know are
/// [`ToolKind::Other`].
pub fn kind_of(name: &str) -> ToolKind {
    if name.starts_with("mcp__") {
        return ToolKind::Mcp;
    }
    match name {
        "Bash" | "BashOutput" | "KillShell" | "KillBash" | "PowerShell" => ToolKind::Shell,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => ToolKind::Edit,
        "Read" | "NotebookRead" => ToolKind::Read,
        "Grep" | "Glob" | "LS" => ToolKind::Search,
        "WebFetch" | "WebSearch" => ToolKind::Web,
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" | "ExitPlanMode"
        | "EnterPlanMode" => ToolKind::Plan,
        _ => ToolKind::Other,
    }
}

/// The shared form of the arguments of Claude Code's `name`; `None` when
/// none of them is one a client shows.
pub fn canonical(name: &str, input: &Value) -> Option<Box<ToolInput>> {
    let text = |field: &str| {
        input
            .get(field)
            .and_then(Value::as_str)
            .and_then(ToolInput::text)
    };
    let mut out = ToolInput::default();
    match kind_of(name) {
        ToolKind::Shell => out.command = text("command"),
        ToolKind::Edit | ToolKind::Read => {
            out.file_path = text("file_path").or_else(|| text("notebook_path"));
        }
        ToolKind::Search => {
            out.pattern = text("pattern");
            out.file_path = text("path");
        }
        ToolKind::Web => {
            out.url = text("url");
            out.query = text("query");
        }
        ToolKind::Mcp => {
            let mut parts = name.splitn(3, "__").skip(1);
            out.server = parts.next().and_then(ToolInput::text);
            out.tool = parts.next().and_then(ToolInput::text);
        }
        ToolKind::Plan | ToolKind::Other => {}
    }
    out.boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn known_tools_should_map_to_their_kind() {
        let kinds: Vec<_> = [
            "Bash",
            "Edit",
            "Write",
            "Read",
            "Grep",
            "Glob",
            "WebFetch",
            "TodoWrite",
            "Task",
        ]
        .into_iter()
        .map(kind_of)
        .collect();

        assert_eq!(
            kinds,
            [
                ToolKind::Shell,
                ToolKind::Edit,
                ToolKind::Edit,
                ToolKind::Read,
                ToolKind::Search,
                ToolKind::Search,
                ToolKind::Web,
                ToolKind::Plan,
                ToolKind::Other
            ]
        );
    }

    #[test]
    fn an_mcp_tool_should_name_its_server_and_tool() {
        let got = canonical("mcp__docs__find__all", &json!({"q": "x"})).map(|c| *c);

        assert_eq!(
            (kind_of("mcp__docs__find__all"), got),
            (
                ToolKind::Mcp,
                Some(ToolInput {
                    server: Some("docs".to_owned()),
                    tool: Some("find__all".to_owned()),
                    ..ToolInput::default()
                })
            )
        );
    }

    #[test]
    fn a_command_should_be_kept_and_a_long_one_cut() {
        let long = "x".repeat(10_000);

        let short = canonical("Bash", &json!({"command": "ls", "timeout": 5})).map(|c| *c);
        let cut = canonical("Bash", &json!({ "command": long })).and_then(|c| c.command);

        assert_eq!(
            (short.and_then(|c| c.command), cut.map(|c| c.len())),
            (
                Some("ls".to_owned()),
                Some(navak_core::event::MAX_CANONICAL_TEXT_BYTES)
            )
        );
    }

    #[test]
    fn a_call_without_shown_arguments_should_have_no_canonical_input() {
        assert_eq!(
            (
                canonical("Edit", &json!({})),
                canonical("Task", &json!({"prompt": "go"}))
            ),
            (None, None)
        );
    }
}
