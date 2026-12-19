//! The tools in MCP form: `tools/list` entries and a dispatcher for `tools/call`.
//!
//! There is deliberately no tool that runs script text in the page.

use serde_json::{Value, json};

use crate::error::ToolError;
use crate::policy::SitePolicy;
use crate::tab::{BrowserTab, HistoryMove, ToolOutput};
use crate::target::CdpTarget;

/// Names of all tools, in the order of [`tool_list`].
pub const TOOL_NAMES: &[&str] = &[
    "browser_nav",
    "browser_viewport",
    "browser_snapshot",
    "browser_wait",
    "browser_click",
    "browser_hover",
    "browser_type",
    "browser_key",
    "browser_screenshot",
    "browser_console",
    "browser_network",
    "browser_picked",
];

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        }
    })
}

fn ref_prop() -> Value {
    json!({ "type": "string", "description": "Element ref from the latest browser_snapshot, such as e12" })
}

/// The `result` of `tools/list`.
pub fn tool_list() -> Value {
    let mut wait = tool(
        "browser_wait",
        "Wait for text in the readable snapshot, an exact public address, or the current main document's network-idle milestone. Choose one condition.",
        json!({
            "text": {"type":"string","minLength":1,"maxLength":200},
            "url": {"type":"string","maxLength":2048,"description":"HTTP(S) address without credentials, query or fragment"},
            "network_idle": {"type":"boolean","const":true},
            "timeout_ms": {"type":"integer","minimum":1,"maximum":10000,"default":5000}
        }),
        &[],
    );
    wait["inputSchema"]["oneOf"] =
        json!([{"required":["text"]},{"required":["url"]},{"required":["network_idle"]}]);
    json!({ "tools": [
        tool("browser_nav",
            "Open an address in the session's tab, or go back, forward or reload. Sites the owner has not allowed are refused.",
            json!({
                "url": { "type": "string", "description": "Address to open (http or https)" },
                "action": { "type": "string", "enum": ["back", "forward", "reload"] }
            }), &[]),
        tool("browser_viewport",
            "Set this tab to a phone or tablet touch viewport, or restore its responsive layout.",
            json!({"preset":{"type":"string","enum":["responsive","phone","tablet"]}}), &["preset"]),
        tool("browser_snapshot",
            "Read the page as an accessibility tree. Interactive elements get refs (e1, e2…) for the other tools; refs of older snapshots stop working.",
            json!({
                "interactive_only": { "type": "boolean", "description": "Only elements with refs" },
                "depth": { "type": "integer", "minimum": 0, "description": "Deepest level to show" }
            }), &[]),
        wait,
        tool("browser_click", "Click an element by ref.", json!({ "ref": ref_prop() }), &["ref"]),
        tool("browser_hover", "Move the pointer over an element by ref.", json!({ "ref": ref_prop() }), &["ref"]),
        tool("browser_type",
            "Type text into a field by ref. Password, payment card and one-time-code fields are refused.",
            json!({
                "ref": ref_prop(),
                "text": { "type": "string" },
                "submit": { "type": "boolean", "description": "Press Enter after typing" }
            }), &["ref", "text"]),
        tool("browser_key",
            "Press a key or a shortcut, such as Enter, Escape, Tab, ArrowDown or Control+a. Text goes through browser_type.",
            json!({ "key": { "type": "string" } }), &["key"]),
        tool("browser_screenshot",
            "A scaled-down JPEG of the visible page or of one element.",
            json!({
                "ref": ref_prop(),
                "max_width": { "type": "integer", "minimum": 64, "maximum": 4096 }
            }), &[]),
        tool("browser_console",
            "Console messages since the previous call.",
            json!({
                "level": { "type": "string", "enum": ["info", "warning", "error"] },
                "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
            }), &[]),
        tool("browser_network",
            "Requests of the page. Without id: the list. With id: headers and the body, capped. Cookies and credentials are hidden.",
            json!({
                "id": { "type": "string" },
                "failed_only": { "type": "boolean" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 300 }
            }), &[]),
        tool("browser_picked",
            "The element the owner picked on the page: selector, markup and styles.",
            json!({}), &[]),
    ]})
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn need<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    str_arg(args, key).ok_or_else(|| ToolError::InvalidArgs(format!("{key} is required")))
}

fn bool_arg(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn usize_arg(args: &Value, key: &str) -> Option<usize> {
    args.get(key).and_then(Value::as_u64).map(|n| n as usize)
}

/// Runs one `tools/call` on `tab`.
pub async fn call_tool<T: CdpTarget>(
    tab: &mut BrowserTab<T>,
    policy: &SitePolicy,
    name: &str,
    args: &Value,
) -> Result<ToolOutput, ToolError> {
    match name {
        "browser_nav" => match (str_arg(args, "url"), str_arg(args, "action")) {
            (Some(url), None) => tab.navigate(policy, url).await,
            (None, Some(a)) => {
                let mv = match a {
                    "back" => HistoryMove::Back,
                    "forward" => HistoryMove::Forward,
                    "reload" => HistoryMove::Reload,
                    other => return Err(ToolError::InvalidArgs(format!("unknown action {other}"))),
                };
                tab.history(policy, mv).await
            }
            _ => Err(ToolError::InvalidArgs("give either url or action".into())),
        },
        "browser_viewport" => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Request {
                preset: crate::ViewportPreset,
            }
            let request: Request = serde::Deserialize::deserialize(args)
                .map_err(|_| ToolError::InvalidArgs("choose responsive, phone or tablet".into()))?;
            tab.viewport(policy, request.preset).await
        }
        "browser_snapshot" => {
            tab.snapshot(
                policy,
                bool_arg(args, "interactive_only"),
                usize_arg(args, "depth"),
            )
            .await
        }
        "browser_wait" => tab.wait_for(policy, args).await,
        "browser_click" => tab.click(policy, need(args, "ref")?).await,
        "browser_hover" => tab.hover(policy, need(args, "ref")?).await,
        "browser_type" => {
            tab.type_text(
                policy,
                need(args, "ref")?,
                need(args, "text")?,
                bool_arg(args, "submit"),
            )
            .await
        }
        "browser_key" => tab.press_key(policy, need(args, "key")?).await,
        "browser_screenshot" => {
            let w = args.get("max_width").and_then(Value::as_f64);
            tab.screenshot(policy, str_arg(args, "ref"), w).await
        }
        "browser_console" => {
            let level = str_arg(args, "level").unwrap_or("info");
            tab.console(policy, level, usize_arg(args, "limit").unwrap_or(50))
                .await
        }
        "browser_network" => {
            tab.network(
                policy,
                str_arg(args, "id"),
                bool_arg(args, "failed_only"),
                usize_arg(args, "limit").unwrap_or(50),
            )
            .await
        }
        "browser_picked" => tab.picked(policy).await,
        other => Err(ToolError::UnknownTool(other.to_owned())),
    }
}

/// Turns a tool result into the `result` of `tools/call`: content blocks and `isError`.
pub fn to_call_result(result: Result<ToolOutput, ToolError>) -> Value {
    match result {
        Ok(ToolOutput::Text(t)) => {
            json!({ "content": [ { "type": "text", "text": t } ], "isError": false })
        }
        Ok(ToolOutput::Image { mime, data }) => {
            json!({ "content": [ { "type": "image", "data": data, "mimeType": mime } ], "isError": false })
        }
        Err(e) => {
            json!({ "content": [ { "type": "text", "text": e.to_string() } ], "isError": true })
        }
    }
}
