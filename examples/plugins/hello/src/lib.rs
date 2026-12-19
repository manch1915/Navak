//! A read-only greeting panel for Navak.

wit_bindgen::generate!({
    path: "../../../crates/navak-plugins/wit",
    world: "plugin",
});

use navak::plugin::types::{Node, NodeKind};

/// Implements the guest side of the Navak plugin interface.
pub struct Hello;

impl Guest for Hello {
    fn activate() -> Result<Vec<Command>, String> {
        Ok(Vec::new())
    }

    fn run_command(_id: String, _args: String) -> Result<(), String> {
        Err("This plugin has no commands".into())
    }

    fn render_panel(panel_id: String, _state: String) -> Result<Panel, String> {
        if panel_id != "greeting" {
            return Err("Unknown panel".into());
        }

        Ok(Panel {
            nodes: vec![Node {
                kind: NodeKind::Text("Hello from Navak!".into()),
                children: Vec::new(),
            }],
        })
    }

    fn on_action(
        _panel_id: String,
        _action: String,
        _payload: String,
        _fields: Vec<FieldValue>,
    ) -> Result<(), String> {
        Err("This panel has no actions".into())
    }

    fn render_tool_card(_call: ToolCall) -> Result<Option<Panel>, String> {
        Ok(None)
    }
}

#[cfg(target_arch = "wasm32")]
export!(Hello);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_panel_is_one_text_node() {
        let panel = Hello::render_panel("greeting".into(), String::new()).unwrap();
        let [node] = panel.nodes.as_slice() else {
            panic!("expected a single greeting node");
        };
        assert!(matches!(&node.kind, NodeKind::Text(text) if text == "Hello from Navak!"));
        assert!(node.children.is_empty());
        assert!(Hello::render_panel("other".into(), String::new()).is_err());
    }
}
