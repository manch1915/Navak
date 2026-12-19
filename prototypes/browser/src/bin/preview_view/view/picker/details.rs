//! Read only the rooted node from the native inspect gesture. No method or selector comes from IPC.
use super::*;
use crate::details::{ATTRS, CUT, Details, MAX_MARKUP, TAGS, layout_value};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    backend_node_id: u32,
    node_type: u8,
    local_name: String,
    #[serde(default)]
    attributes: super::attributes::Attributes<true>,
    #[serde(default)]
    child_node_count: usize,
    #[serde(default)]
    children: Vec<Node>,
}
impl Node {
    fn tag(&self) -> &str {
        if TAGS.contains(&self.local_name.as_str()) {
            &self.local_name
        } else {
            "element"
        }
    }
}

struct Markup {
    text: String,
    before_marker: usize,
}

impl Markup {
    fn push(&mut self, token: &str) -> Option<()> {
        if self.text.len() + token.len() > MAX_MARKUP {
            return None;
        }
        self.text.push_str(token);
        if self.text.len() <= MAX_MARKUP - CUT.len() {
            self.before_marker = self.text.len();
        }
        Some(())
    }

    fn node(&mut self, node: &Node) -> Option<()> {
        if node.node_type == 3 {
            return self.push("…");
        }
        if node.node_type != 1 {
            return Some(());
        }
        let tag = node.tag();
        let mut open = format!("<{tag}");
        for &key in ATTRS {
            if node.attributes.has(key) {
                let shown = if tag == "input" && key == "type" && node.attributes.password {
                    "password"
                } else {
                    "…"
                };
                write!(open, " {key}=\"{shown}\"").ok()?;
            }
        }
        open.push('>');
        self.push(&open)?;
        if matches!(tag, "input" | "img") {
            return Some(());
        }
        if matches!(tag, "textarea" | "select" | "option" | "output" | "element")
            || node.attributes.has("contenteditable")
        {
            if node.child_node_count > 0 {
                self.push("…")?;
            }
        } else {
            for child in &node.children {
                self.node(child)?;
            }
            if node.child_node_count > node.children.len() {
                return None;
            }
        }
        self.push(&format!("</{tag}>"))
    }

    fn render(node: &Node) -> (String, bool) {
        let mut html = Self {
            text: String::new(),
            before_marker: 0,
        };
        let cut = html.node(node).is_none();
        if cut {
            html.text.truncate(html.before_marker);
            html.text.push_str(CUT);
        }
        (html.text, cut)
    }
}

fn ident(value: &str) -> Option<String> {
    if value.is_empty() || value.len() > 64 || value.contains('\0') {
        return None;
    }
    let mut escaped = String::new();
    for (i, c) in value.chars().enumerate() {
        if c.is_ascii_alphabetic() || c == '_' || (i > 0 && (c == '-' || c.is_ascii_digit())) {
            escaped.push(c);
        } else {
            write!(escaped, "\\{:x} ", u32::from(c)).ok()?;
        }
    }
    Some(escaped)
}

fn call(
    view: &ICoreWebView2,
    method: &'static str,
    params: Value,
    limit: usize,
    end: Instant,
    poll: &mut impl FnMut() -> Result<()>,
) -> Result<Option<String>> {
    poll()?;
    let (tx, rx) = channel();
    let completed: ICoreWebView2CallDevToolsProtocolMethodCompletedHandler =
        BoundedReply { limit, tx }.into();
    // SAFETY: only this module's fixed DOM/CSS methods can reach the gesture's WebView on its STA.
    let name = match method {
        // These two operations are local to the native gesture. Neither is exposed to a caller.
        "DOM.querySelectorAll" | "CSS.disable" => HSTRING::from(method),
        _ => cdp_method::checked(Caller::Owner, method)?,
    };
    let dispatched = unsafe {
        view.CallDevToolsProtocolMethod(&name, &HSTRING::from(params.to_string()), &completed)
    };
    if dispatched.is_err() {
        return Ok(None);
    }
    let reply = wait(&rx, end, &mut *poll)?;
    poll()?;
    Ok(reply)
}

fn unique(
    view: &ICoreWebView2,
    root: u32,
    front: u32,
    selector: &str,
    end: Instant,
    poll: &mut impl FnMut() -> Result<()>,
) -> Result<bool> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Matches {
        node_ids: [u32; 1],
    }
    let reply = call(
        view,
        "DOM.querySelectorAll",
        json!({"nodeId":root,"selector":selector}),
        128,
        end,
        poll,
    )?;
    Ok(reply
        .as_deref()
        .and_then(|s| serde_json::from_str::<Matches>(s).ok())
        .is_some_and(|m| m.node_ids == [front]))
}

pub(super) fn stop_css(view: &ICoreWebView2, poll: &mut impl FnMut() -> Result<()>) -> Result<()> {
    // A navigation or Escape can interrupt the previously dispatched CSS.enable.
    // WebView2 processes the cleanup command after it on this target.
    let _ = call(
        view,
        "CSS.disable",
        json!({}),
        128,
        Instant::now() + CALL_TIMEOUT,
        poll,
    )?;
    Ok(())
}

fn computed(
    view: &ICoreWebView2,
    front: u32,
    enable: bool,
    end: Instant,
    poll: &mut impl FnMut() -> Result<()>,
) -> Result<Option<Vec<(String, String)>>> {
    // A fixture may leave the CSS domain disabled to exercise a real CDP error.
    if enable
        && !call(view, "CSS.enable", json!({}), 128, end, poll)?.is_some_and(|s| s.trim() == "{}")
    {
        return Ok(None);
    }
    let result = call(
        view,
        "CSS.getComputedStyleForNode",
        json!({"nodeId":front}),
        96 * 1024,
        end,
        poll,
    );
    if enable {
        ensure!(
            call(view, "CSS.disable", json!({}), 128, end, poll)?.is_some_and(|s| s.trim() == "{}"),
            Refused("picker")
        );
    }
    let Some(json) = result?.and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
        return Ok(None);
    };
    Ok(json["computedStyle"].as_array().map(|rows| {
        rows.iter()
            .filter_map(|row| {
                let key = row["name"].as_str()?;
                let value = row["value"].as_str()?;
                layout_value(key, value).then(|| (key.to_owned(), value.to_owned()))
            })
            .take(4)
            .collect()
    }))
}

pub(super) struct Selected {
    pub root: u32,
    pub front: u32,
    pub backend: u32,
    pub nth_type: Option<usize>,
    pub public_names: bool,
}

impl Selected {
    pub(super) fn collect(
        &self,
        view: &ICoreWebView2,
        element: &Element,
        css: bool,
        end: Instant,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<Option<Details>> {
        #[derive(Deserialize)]
        struct Description {
            node: Node,
        }
        let mut found = None;
        for depth in [4, 0] {
            let json = call(
                view,
                "DOM.describeNode",
                json!({"nodeId":self.front,"depth":depth,"pierce":false}),
                64 * 1024,
                end,
                poll,
            )?;
            if let Some(node) = json
                .and_then(|s| serde_json::from_str::<Description>(&s).ok())
                .map(|d| d.node)
            {
                found = Some(node);
                break;
            }
        }
        if !unique(view, self.root, self.front, &element.selector, end, poll)? {
            return Ok(None);
        }
        let Some(node) = found else {
            return Ok(Some(Details {
                selector: element.selector.clone(),
                html: format!("<{}>{CUT}", element.tag),
                html_truncated: true,
                computed: computed(view, self.front, css, end, poll)?,
            }));
        };
        if node.backend_node_id != self.backend || node.node_type != 1 {
            return Ok(None);
        }
        let (html, html_truncated) = Markup::render(&node);
        let mut candidates = Vec::new();
        if self.public_names {
            if let Some(id) = node.attributes.id.as_deref().and_then(ident) {
                candidates.push(format!("#{id}"));
            }
            if let Some(id) = node.attributes.test_id.as_deref().and_then(ident) {
                candidates.push(format!("[data-testid={id}]"));
            }
        }
        if let Some((parent, _)) = element.selector.rsplit_once(" > ")
            && let Some(pos) = self.nth_type
        {
            let tag = node.tag();
            if self.public_names
                && let Some(classes) = node.attributes.classes.as_deref()
                && classes.len() <= 128
            {
                for name in classes.split_ascii_whitespace().take(3).filter_map(ident) {
                    candidates.push(format!("{parent} > {tag}.{name}"));
                }
            }
            candidates.push(format!("{parent} > {tag}:nth-of-type({pos})"));
        }
        let mut selector = element.selector.clone();
        for candidate in candidates {
            if candidate.len() <= 1024
                && unique(view, self.root, self.front, &candidate, end, poll)?
            {
                selector = candidate;
                break;
            }
        }
        let details = Details {
            selector,
            html,
            html_truncated,
            computed: computed(view, self.front, css, end, poll)?,
        };
        Ok(details.valid().then_some(details))
    }
}
