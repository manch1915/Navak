//! The "pick an element" attachment: what the agent gets when the owner clicks an element.
//!
//! The selector and the markup are built from `DOM.getDocument`, with no script run in the
//! page. The markup is serialized here rather than taken from `DOM.getOuterHTML`, so that
//! field values can be masked on the way out. Styles come from the experimental `CSS`
//! domain; if it fails, the attachment goes without them.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};

use navak_redact::Redactor;
use serde::Serialize;
use serde_json::{Value, json};

use crate::error::ToolError;
use crate::fields::sensitive_reason;
use crate::markers::wrap_page_data;
use crate::methods::{Caller, GuardedTarget};
use crate::target::CdpTarget;

/// Cap on the element's markup, in bytes.
pub const MAX_HTML_BYTES: usize = 4 * 1024;
/// Cap on the number of CSS declarations.
pub const MAX_RULES: usize = 30;
/// What a masked value is replaced with.
pub const MASK: &str = "…";
// Bounds on the selected data, independent of the browser reply already in memory.
const MAX_URL_BYTES: usize = 2048;
const MAX_SELECTOR_BYTES: usize = 1024;
const MAX_PROPERTY_BYTES: usize = 96;
const MAX_CSS_VALUE_BYTES: usize = 512;
const MAX_STYLE_BYTES: usize = 8 * 1024;
const MAX_REDACTION_INPUT: usize = 16 * 1024;
const MAX_HTML_DEPTH: usize = 128;
const TRUNCATION_MARKER: &str = "<!-- truncated -->";

/// Computed properties always reported, besides those the rules set.
const BASE_COMPUTED: &[&str] = &[
    "display",
    "position",
    "width",
    "height",
    "margin",
    "padding",
    "color",
    "background-color",
    "font-family",
    "font-size",
    "font-weight",
];

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

/// One CSS declaration that applies to the element.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CssDeclaration {
    /// The rule's selector, or `style=""` for the inline style.
    pub selector: String,
    /// Property name.
    pub property: String,
    /// Declared value.
    pub value: String,
}

/// The element's border box in page pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

/// The attachment sent to the agent. For a picked element the URL, selector, markup,
/// and all style strings total at most 15 KiB. Even with six-byte JSON escapes for
/// every byte, the bounded arrays and fixed keys keep compact JSON below 96 KiB.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PageElement {
    /// The page address.
    pub url: String,
    /// A selector that matches only this element, if one could be built.
    pub selector: Option<String>,
    /// The element's markup, field values masked, at most [`MAX_HTML_BYTES`].
    pub html: String,
    /// The markup was cut.
    pub html_truncated: bool,
    /// Up to [`MAX_RULES`] declarations from author styles.
    pub rules: Vec<CssDeclaration>,
    /// Computed values of the properties the rules set plus a few basic ones.
    pub computed: Vec<(String, String)>,
    /// Whether the CSS domain answered.
    pub styles_available: bool,
    /// The element's box.
    pub bounds: Option<Rect>,
}

impl PageElement {
    /// The attachment as text for the agent, inside page-data markers.
    pub fn to_agent_text(&self) -> String {
        let mut text = LimitedText::new(crate::markers::MAX_OUTPUT_BYTES);
        if self.write_agent_text(&mut text).is_err() {
            text.mark_cut(MASK);
        }
        wrap_page_data(&text.text, crate::markers::MAX_OUTPUT_BYTES)
    }

    fn write_agent_text(&self, t: &mut LimitedText) -> fmt::Result {
        writeln!(t, "url: {}", self.url)?;
        writeln!(
            t,
            "selector: {}",
            self.selector.as_deref().unwrap_or("(none)")
        )?;
        if let Some(b) = self.bounds {
            writeln!(t, "box: x={} y={} w={} h={}", b.x, b.y, b.width, b.height)?;
        }
        writeln!(
            t,
            "html{}:\n{}",
            if self.html_truncated {
                " (truncated)"
            } else {
                ""
            },
            self.html
        )?;
        if self.styles_available {
            t.write_str("rules:\n")?;
            for r in &self.rules {
                writeln!(t, "  {} {{ {}: {} }}", r.selector, r.property, r.value)?;
            }
            t.write_str("computed:\n")?;
            for (k, v) in &self.computed {
                writeln!(t, "  {k}: {v}")?;
            }
        } else {
            t.write_str("styles: not available\n")?;
        }
        Ok(())
    }
}

/// A DOM node from `DOM.getDocument`, reduced to what the picker needs.
struct Node<'a> {
    v: &'a Value,
    parent: Option<usize>,
}

fn attributes(v: &Value) -> impl Iterator<Item = (&str, &str)> {
    v["attributes"]
        .as_array()
        .into_iter()
        .flat_map(|a| a.chunks(2))
        .filter_map(|pair| {
            Some((
                pair.first()?.as_str()?,
                pair.get(1).and_then(Value::as_str).unwrap_or_default(),
            ))
        })
}

fn attr_value<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    attributes(v)
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, value)| value)
}

fn tag(v: &Value) -> Option<Cow<'_, str>> {
    if let Some(name) = v["localName"].as_str().filter(|s| !s.is_empty()) {
        return (name.len() <= MAX_SELECTOR_BYTES).then_some(Cow::Borrowed(name));
    }
    let name = v["nodeName"].as_str()?;
    (name.len() <= MAX_SELECTOR_BYTES).then(|| Cow::Owned(name.to_ascii_lowercase()))
}

fn sensitive(v: &Value, tag: &str) -> bool {
    // Preserve the complete input to the shared privacy classifier. Clipping a field
    // could hide a sensitive token; excessive attribute data is treated as private.
    let mut fields = Vec::new();
    let mut left = MAX_REDACTION_INPUT;
    for (key, value) in attributes(v) {
        let bytes = 2 * size_of::<String>() + key.len() + value.len();
        let Some(remaining) = left.checked_sub(bytes) else {
            return true;
        };
        left = remaining;
        fields.push(key.to_owned());
        fields.push(value.to_owned());
    }
    sensitive_reason(tag, &fields).is_some()
}

fn flatten(root: &Value) -> Vec<Node<'_>> {
    let mut out = vec![Node {
        v: root,
        parent: None,
    }];
    let mut i = 0;
    while i < out.len() {
        let v = out[i].v;
        for c in v["children"].as_array().into_iter().flatten() {
            out.push(Node {
                v: c,
                parent: Some(i),
            });
        }
        i += 1;
    }
    out
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn is_element(v: &Value) -> bool {
    v["nodeType"].as_i64() == Some(1)
}

fn stable_class(class: &str) -> bool {
    // Prefer short semantic names to generated identifiers and transient UI states.
    class.starts_with(|c: char| c.is_ascii_lowercase())
        && class
            .bytes()
            .all(|b| b.is_ascii_lowercase() || matches!(b, b'-' | b'_'))
        && !["css-", "sc-", "is-", "has-"]
            .iter()
            .any(|&prefix| class.starts_with(prefix))
        && !matches!(
            class,
            "active" | "selected" | "checked" | "disabled" | "open" | "focus" | "hover"
        )
}

fn distinguishing_class(
    nodes: &[Node<'_>],
    siblings: &[usize],
    current: usize,
    tag: &str,
    positional: &str,
    safe: impl Fn(&str) -> bool,
) -> Option<String> {
    let v = nodes[current].v;
    if sensitive(v, tag) {
        return None;
    }
    let mut candidates: HashSet<_> = attr_value(v, "class")
        .filter(|s| s.len() <= MAX_REDACTION_INPUT)?
        .split_ascii_whitespace()
        .filter(|class| {
            class.len() + 1 < positional.len()
                && stable_class(class)
                && safe(class)
                && safe(&format!("{tag}.{class}"))
        })
        .collect();
    for &i in siblings {
        if candidates.is_empty() {
            return None;
        }
        if i == current {
            continue;
        }
        if let Some(classes) = attr_value(nodes[i].v, "class") {
            for token in classes.split_ascii_whitespace() {
                // Quirks-mode class selectors also match ASCII case variants.
                if token.len() < positional.len() {
                    candidates.remove(token.to_ascii_lowercase().as_str());
                }
            }
        }
    }
    candidates
        .into_iter()
        .min_by_key(|&class| (class.len(), class))
        .map(str::to_owned)
}

/// Builds a selector that matches only the node at `idx`: by a unique id, then by a unique
/// `data-testid`, then a child path using distinguishing classes or `:nth-of-type`.
fn unique_selector(nodes: &[Node<'_>], idx: usize, masks: PickMasks<'_>) -> Option<String> {
    let safe = |value: &str| masks.permits(value);
    let mut ids: HashMap<&str, usize> = HashMap::new();
    let mut testids: HashMap<&str, usize> = HashMap::new();
    for n in nodes.iter().filter(|n| is_element(n.v)) {
        if let Some(id) = attr_value(n.v, "id").filter(|s| s.len() <= MAX_SELECTOR_BYTES) {
            *ids.entry(id).or_default() += 1;
        }
        if let Some(t) = attr_value(n.v, "data-testid").filter(|s| s.len() <= MAX_SELECTOR_BYTES) {
            *testids.entry(t).or_default() += 1;
        }
    }
    let unique_id = |i: usize| {
        let v = nodes[i].v;
        if sensitive(v, &tag(v)?) {
            return None;
        }
        attr_value(v, "id")
            .filter(|id| {
                id.len() < MAX_SELECTOR_BYTES
                    && is_ident(id)
                    && ids.get(*id) == Some(&1)
                    && safe(id)
            })
            .map(|id| format!("#{id}"))
            .filter(|selector| safe(selector))
    };
    if let Some(s) = unique_id(idx) {
        return Some(s);
    }
    let v = nodes[idx].v;
    if !sensitive(v, &tag(v)?)
        && let Some(t) = attr_value(v, "data-testid")
            .filter(|t| t.len() <= MAX_SELECTOR_BYTES && testids.get(*t) == Some(&1) && safe(t))
    {
        let selector = format!(
            "[data-testid=\"{}\"]",
            t.replace('\\', "\\\\").replace('"', "\\\"")
        );
        if selector.len() <= MAX_SELECTOR_BYTES && safe(&selector) {
            return Some(selector);
        }
    }
    let mut steps = Vec::new();
    let mut cur = idx;
    let mut bytes = 0;
    loop {
        let n = &nodes[cur];
        let t = tag(n.v)?;
        let parent = n.parent.filter(|&p| is_element(nodes[p].v));
        let mut step = t.to_string();
        if let Some(p) = parent {
            let same: Vec<usize> = nodes
                .iter()
                .enumerate()
                .filter(|(_, s)| {
                    s.parent == Some(p)
                        && is_element(s.v)
                        && tag(s.v).as_deref() == Some(t.as_ref())
                })
                .map(|(i, _)| i)
                .collect();
            if same.len() > 1 {
                let pos = same.iter().position(|&i| i == cur).unwrap_or(0) + 1;
                let positional = format!(":nth-of-type({pos})");
                if let Some(class) = distinguishing_class(nodes, &same, cur, &t, &positional, safe)
                {
                    let _ = write!(step, ".{class}");
                } else {
                    step.push_str(&positional);
                }
            }
        }
        bytes += step.len() + if steps.is_empty() { 0 } else { 3 };
        if bytes > MAX_SELECTOR_BYTES {
            return None;
        }
        steps.push(step);
        match parent {
            Some(p) => {
                if let Some(anchor) = unique_id(p) {
                    if bytes + 3 + anchor.len() > MAX_SELECTOR_BYTES {
                        return None;
                    }
                    steps.push(anchor);
                    break;
                }
                cur = p;
            }
            None => break,
        }
    }
    steps.reverse();
    let selector = steps.join(" > ");
    safe(&selector).then_some(selector)
}

#[derive(Clone, Copy)]
struct PickMasks<'a> {
    primary: Option<&'a Redactor>,
    additional: Option<&'a Redactor>,
}

impl PickMasks<'_> {
    fn enabled(self) -> bool {
        self.primary.is_some() || self.additional.is_some()
    }

    fn permits(self, text: &str) -> bool {
        [self.primary, self.additional]
            .into_iter()
            .flatten()
            .all(|rules| rules.find(text).is_empty())
    }

    fn mask(self, text: &str) -> Cow<'_, str> {
        let mut masked = None;
        for rules in [self.primary, self.additional].into_iter().flatten() {
            let result = rules.redact(text);
            if result.is_clean() {
                continue;
            }
            // Conflicting replacements may overlap. Suppress this field in full
            // so neither rule set can expose a fragment preserved by the other.
            if masked.as_ref().is_some_and(|first| first != &result.text) {
                return Cow::Borrowed(MASK);
            }
            masked = Some(result.text);
        }
        masked.map_or(Cow::Borrowed(text), Cow::Owned)
    }
}

// Cap allocations while writing; a failed write preserves the UTF-8 prefix that fits.
struct LimitedText {
    text: String,
    limit: usize,
}

impl LimitedText {
    fn new(limit: usize) -> Self {
        Self {
            text: String::new(),
            limit,
        }
    }

    fn mark_cut(&mut self, marker: &str) {
        self.text
            .truncate(self.text.floor_char_boundary(self.limit - marker.len()));
        self.text.push_str(marker);
    }
}

impl fmt::Write for LimitedText {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let left = self.limit - self.text.len();
        if value.len() <= left {
            self.text.push_str(value);
            return Ok(());
        }
        self.text
            .push_str(&value[..value.floor_char_boundary(left)]);
        Err(fmt::Error)
    }
}

fn bounded_field(text: &str, masks: PickMasks<'_>, limit: usize) -> String {
    // Without the full input a match crossing the cutoff is unknowable. Suppress such
    // fields before invoking the masks, which allocates for the entire input.
    if masks.enabled() && text.len() > MAX_REDACTION_INPUT {
        return MASK.to_owned();
    }
    let mut out = LimitedText::new(limit);
    if out.write_str(&masks.mask(text)).is_err() {
        out.mark_cut(MASK);
    }
    out.text
}

fn private_contents(v: &Value, tag: &str) -> bool {
    matches!(tag, "textarea" | "option" | "output" | "script")
        || attr_value(v, "contenteditable").is_some_and(|value| {
            value.is_empty()
                || value.eq_ignore_ascii_case("true")
                || value.eq_ignore_ascii_case("plaintext-only")
        })
}

fn escaped(out: &mut LimitedText, raw: &str, attribute: bool, masks: PickMasks<'_>) -> fmt::Result {
    if masks.enabled() && raw.len() > MAX_REDACTION_INPUT {
        return Err(fmt::Error);
    }
    for ch in masks.mask(raw).chars() {
        match ch {
            '&' => out.write_str("&amp;")?,
            '<' => out.write_str("&lt;")?,
            '>' => out.write_str("&gt;")?,
            '"' if attribute => out.write_str("&quot;")?,
            _ => out.write_char(ch)?,
        }
    }
    Ok(())
}

fn markup(v: &Value, masks: PickMasks<'_>) -> (String, bool) {
    let mut out = LimitedText::new(if masks.enabled() {
        MAX_REDACTION_INPUT
    } else {
        MAX_HTML_BYTES
    });
    let cut = serialize(v, &mut out, masks, 0).is_err();
    if masks.enabled() && cut {
        // A secret can span adjacent text nodes, attribute syntax or escaped entities.
        // An incomplete assembled fragment cannot safely pass the final whole-markup scan.
        return (TRUNCATION_MARKER.to_owned(), true);
    }
    let masked = masks.mask(&out.text);
    let mut result = LimitedText::new(MAX_HTML_BYTES);
    let cut = result.write_str(&masked).is_err() || cut;
    if cut {
        result.mark_cut(TRUNCATION_MARKER);
    }
    (result.text, cut)
}

/// Masks form values at their source, before escaping can disguise a known secret.
fn serialize(v: &Value, out: &mut LimitedText, masks: PickMasks<'_>, depth: usize) -> fmt::Result {
    if depth >= MAX_HTML_DEPTH {
        return Err(fmt::Error);
    }
    match v["nodeType"].as_i64() {
        Some(3) => escaped(
            out,
            v["nodeValue"].as_str().unwrap_or_default(),
            false,
            masks,
        )?,
        Some(1) => {
            let t = tag(v).ok_or(fmt::Error)?;
            let sensitive = sensitive(v, &t);
            write!(out, "<{t}")?;
            for (k, val) in attributes(v) {
                if k.len() > MAX_REDACTION_INPUT {
                    return Err(fmt::Error);
                }
                let lk = k.to_ascii_lowercase();
                let masked = (sensitive && !(lk == "type" && val.eq_ignore_ascii_case("password")))
                    || (matches!(
                        lk.as_str(),
                        "value" | "data-value" | "aria-valuenow" | "aria-valuetext"
                    ) && matches!(
                        t.as_ref(),
                        "input" | "textarea" | "select" | "option" | "button" | "output"
                    ))
                    || (lk == "label" && t == "option")
                    || navak_redact::is_secret_key(&lk);
                write!(out, " {k}=\"")?;
                if masked {
                    out.write_str(MASK)?;
                } else {
                    escaped(out, val, true, masks)?;
                }
                out.write_char('"')?;
            }
            out.write_char('>')?;
            if VOID.contains(&t.as_ref()) {
                return Ok(());
            }
            if private_contents(v, &t) {
                out.write_str(MASK)?;
            } else {
                for c in v["children"].as_array().into_iter().flatten() {
                    serialize(c, out, masks, depth + 1)?;
                }
            }
            write!(out, "</{t}>")?;
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn quad_rect(q: &Value) -> Option<Rect> {
    let p: Vec<f64> = q
        .as_array()?
        .iter()
        .filter_map(Value::as_f64)
        .take(9)
        .collect();
    if p.len() != 8 {
        return None;
    }
    let xs = [p[0], p[2], p[4], p[6]];
    let ys = [p[1], p[3], p[5], p[7]];
    let min = |a: [f64; 4]| a.iter().copied().fold(f64::INFINITY, f64::min);
    let max = |a: [f64; 4]| a.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Some(Rect {
        x: min(xs),
        y: min(ys),
        width: max(xs) - min(xs),
        height: max(ys) - min(ys),
    })
}

/// Builds the attachment for the element with `backend_node_id` (from
/// `Overlay.inspectNodeRequested`). The optional redactor covers all attachment text.
pub async fn pick_element<T: CdpTarget>(
    target: &mut GuardedTarget<T>,
    backend_node_id: i64,
    url: &str,
    redactor: Option<&Redactor>,
) -> Result<PageElement, ToolError> {
    capture_element(
        target,
        backend_node_id,
        url,
        PickMasks {
            primary: redactor,
            additional: None,
        },
    )
    .await
}

pub(crate) async fn pick_for_tab<T: CdpTarget>(
    target: &mut GuardedTarget<T>,
    backend_node_id: i64,
    url: &str,
    owner: &Redactor,
    additional: Option<&Redactor>,
) -> Result<(PageElement, String), ToolError> {
    let location = crate::diagnostics::address(url, owner);
    let location = match additional {
        Some(rules) => crate::diagnostics::address(&location, rules),
        None => location,
    };
    let masks = PickMasks {
        primary: Some(owner),
        additional,
    };
    let element = capture_element(target, backend_node_id, &location, masks).await?;
    let mut body = LimitedText::new(crate::MAX_OUTPUT_BYTES);
    element
        .write_agent_text(&mut body)
        .map_err(|_| ToolError::NothingPicked)?;
    // Joining fields or escaping a page marker can form a new match. Check the
    // complete representations before clipping, then the exact bytes we cache.
    if !masks.permits(&body.text) {
        return Err(ToolError::NothingPicked);
    }
    let escaped = crate::markers::defuse(&body.text);
    if !masks.permits(&escaped) {
        return Err(ToolError::NothingPicked);
    }
    let display = wrap_page_data(&escaped, crate::MAX_OUTPUT_BYTES);
    if !masks.permits(&display) {
        return Err(ToolError::NothingPicked);
    }
    Ok((element, display))
}

async fn capture_element<T: CdpTarget>(
    target: &mut GuardedTarget<T>,
    backend_node_id: i64,
    url: &str,
    masks: PickMasks<'_>,
) -> Result<PageElement, ToolError> {
    let owner = Caller::Owner;
    let doc = target
        .call_as(
            owner,
            "DOM.getDocument",
            json!({ "depth": -1, "pierce": false }),
        )
        .await?;
    let nodes = flatten(&doc["root"]);
    let idx = nodes
        .iter()
        .position(|n| n.v["backendNodeId"].as_i64() == Some(backend_node_id));

    let (selector, (html, html_truncated), node_id) = match idx {
        Some(i) => {
            let inside_field = std::iter::successors(nodes[i].parent, |&p| nodes[p].parent)
                .any(|p| tag(nodes[p].v).is_none_or(|t| private_contents(nodes[p].v, &t)));
            let node = nodes[i].v;
            // Matched selectors and computed CSS can repeat private attributes verbatim.
            let private_style = inside_field
                || tag(node).is_none_or(|t| private_contents(node, &t) || sensitive(node, &t));
            (
                (!inside_field)
                    .then(|| unique_selector(&nodes, i, masks))
                    .flatten(),
                if inside_field {
                    (MASK.to_owned(), false)
                } else {
                    markup(node, masks)
                },
                node["nodeId"].as_i64().filter(|_| !private_style),
            )
        }
        // In a frame or a shadow root the main document does not reach.
        None => (None, (String::new(), false), None),
    };

    let bounds = target
        .call_as(
            owner,
            "DOM.getBoxModel",
            json!({ "backendNodeId": backend_node_id }),
        )
        .await
        .ok()
        .and_then(|m| quad_rect(&m["model"]["border"]));

    let mut rules = Vec::new();
    let mut computed = Vec::new();
    let mut styles_available = false;
    if let Some(node_id) = node_id {
        let matched = target
            .call_as(
                owner,
                "CSS.getMatchedStylesForNode",
                json!({ "nodeId": node_id }),
            )
            .await;
        if let Ok(m) = matched {
            styles_available = true;
            let mut remaining = MAX_STYLE_BYTES;
            let mut wanted: HashSet<&str> = BASE_COMPUTED.iter().copied().collect();
            collect_rules(&m, masks, &mut remaining, &mut wanted, &mut rules);
            if let Ok(c) = target
                .call_as(
                    owner,
                    "CSS.getComputedStyleForNode",
                    json!({ "nodeId": node_id }),
                )
                .await
            {
                for p in c["computedStyle"].as_array().into_iter().flatten() {
                    let name = p["name"].as_str().unwrap_or_default();
                    if name.len() <= MAX_PROPERTY_BYTES && wanted.remove(name) {
                        let property = bounded_field(name, masks, MAX_PROPERTY_BYTES);
                        let value = bounded_field(
                            p["value"].as_str().unwrap_or_default(),
                            masks,
                            MAX_CSS_VALUE_BYTES,
                        );
                        let Some(left) = remaining.checked_sub(property.len() + value.len()) else {
                            break;
                        };
                        remaining = left;
                        computed.push((property, value));
                    }
                    if wanted.is_empty() {
                        break;
                    }
                }
            }
        }
    }
    Ok(PageElement {
        url: bounded_field(url, masks, MAX_URL_BYTES),
        selector,
        html,
        html_truncated,
        rules,
        computed,
        styles_available,
        bounds,
    })
}

fn collect_rules<'a>(
    m: &'a Value,
    masks: PickMasks<'_>,
    remaining: &mut usize,
    wanted: &mut HashSet<&'a str>,
    out: &mut Vec<CssDeclaration>,
) {
    let mut push = |selector: &str, style: &'a Value| {
        for p in style["cssProperties"].as_array().into_iter().flatten() {
            if out.len() >= MAX_RULES {
                return false;
            }
            let disabled = p["disabled"].as_bool().unwrap_or(false);
            let parsed = p["parsedOk"].as_bool().unwrap_or(true);
            let (Some(name), Some(value)) = (p["name"].as_str(), p["value"].as_str()) else {
                continue;
            };
            // Longhands the browser derived from a shorthand carry no `text`; skip them.
            if disabled
                || !parsed
                || name.len() > MAX_PROPERTY_BYTES
                || value.is_empty()
                || p.get("text").is_none()
            {
                continue;
            }
            let declaration = CssDeclaration {
                selector: bounded_field(selector, masks, MAX_SELECTOR_BYTES),
                property: bounded_field(name, masks, MAX_PROPERTY_BYTES),
                value: bounded_field(value, masks, MAX_CSS_VALUE_BYTES),
            };
            let size =
                declaration.selector.len() + declaration.property.len() + declaration.value.len();
            let Some(left) = remaining.checked_sub(size) else {
                return false;
            };
            *remaining = left;
            wanted.insert(name);
            out.push(declaration);
        }
        true
    };
    if !push("style=\"\"", &m["inlineStyle"]) {
        return;
    }
    // The protocol lists matched rules from the least to the most specific.
    for r in m["matchedCSSRules"].as_array().into_iter().flatten().rev() {
        let rule = &r["rule"];
        if rule["origin"].as_str() == Some("user-agent") {
            continue;
        }
        if !push(
            rule["selectorList"]["text"].as_str().unwrap_or_default(),
            &rule["style"],
        ) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeTarget;
    use crate::target::CdpError;

    fn el(id: i64, tag: &str, attrs: &[&str], children: Vec<Value>) -> Value {
        json!({ "nodeId": id, "backendNodeId": id, "nodeType": 1, "nodeName": tag.to_uppercase(),
                "localName": tag, "attributes": attrs, "children": children })
    }

    fn txt(id: i64, value: &str) -> Value {
        json!({ "nodeId": id, "backendNodeId": id, "nodeType": 3, "nodeName": "#text", "nodeValue": value })
    }

    fn sample_document() -> Value {
        let form = el(
            6,
            "form",
            &["id", "login"],
            vec![
                el(
                    7,
                    "input",
                    &[
                        "type",
                        "password",
                        "value",
                        "hunter2",
                        "data-preview",
                        "hunter2",
                    ],
                    vec![],
                ),
                el(
                    8,
                    "input",
                    &["type", "text", "name", "user", "value", "alice"],
                    vec![],
                ),
                el(9, "textarea", &[], vec![txt(10, "draft note")]),
                el(
                    11,
                    "button",
                    &["data-testid", "go"],
                    vec![txt(12, "Sign <in>")],
                ),
                el(15, "option", &[], vec![txt(16, "private selection")]),
                el(
                    17,
                    "div",
                    &["contenteditable", "true"],
                    vec![txt(18, "unsent text")],
                ),
            ],
        );
        let body = el(
            3,
            "body",
            &[],
            vec![
                el(4, "div", &["class", "row"], vec![]),
                el(
                    5,
                    "div",
                    &["class", "row"],
                    vec![
                        form,
                        el(
                            13,
                            "span",
                            &[
                                "id",
                                "dup",
                                "class",
                                "row css-temp active hidden buyer42 featured",
                            ],
                            vec![],
                        ),
                        el(
                            14,
                            "span",
                            &["id", "dup", "class", "row generated-long-identifier"],
                            vec![],
                        ),
                    ],
                ),
            ],
        );
        let html = el(2, "html", &[], vec![body]);
        json!({ "root": { "nodeId": 1, "backendNodeId": 1, "nodeType": 9, "nodeName": "#document", "children": [html] } })
    }

    fn picker_target() -> FakeTarget {
        FakeTarget::new("https://shop.test/")
            .on("DOM.getDocument", sample_document())
            .on("DOM.getBoxModel", json!({ "model": { "border": [10,20, 110,20, 110,50, 10,50] } }))
            .on("CSS.getMatchedStylesForNode", json!({
                "inlineStyle": { "cssProperties": [ { "name": "color", "value": "red", "text": "color: red" } ] },
                "matchedCSSRules": [
                    { "rule": { "origin": "user-agent", "selectorList": { "text": "form" }, "style": { "cssProperties": [ { "name": "display", "value": "block", "text": "display: block" } ] } } },
                    { "rule": { "origin": "regular", "selectorList": { "text": ".row form" }, "style": { "cssProperties": [
                        { "name": "margin", "value": "4px", "text": "margin: 4px" },
                        { "name": "margin-top", "value": "4px" },
                        { "name": "padding", "value": "1px", "text": "padding: 1px", "disabled": true }
                    ] } } }
                ]
            }))
            .on("CSS.getComputedStyleForNode", json!({ "computedStyle": [
                { "name": "color", "value": "rgb(255, 0, 0)" }, { "name": "margin", "value": "4px" },
                { "name": "z-index", "value": "auto" }, { "name": "font-size", "value": "16px" }
            ] }))
    }

    #[tokio::test]
    async fn builds_masked_attachment_with_styles() {
        let mut t = GuardedTarget::new(picker_target());
        let Ok(el) = pick_element(&mut t, 6, "https://shop.test/", None).await else {
            panic!("pick failed")
        };
        assert_eq!(el.selector.as_deref(), Some("#login"));
        assert!(!el.html.contains("hunter2"), "password value is masked");
        assert!(!el.html.contains("alice"), "field values are masked");
        assert!(!el.html.contains("draft note"), "textarea text is masked");
        assert!(
            !el.html.contains("private selection"),
            "an option's implicit value is masked"
        );
        assert!(!el.html.contains("unsent text"), "editable text is masked");
        assert!(el.html.contains("Sign &lt;in&gt;"));
        assert!(el.html.starts_with("<form id=\"login\">"));
        assert!(!el.html_truncated);
        assert!(el.styles_available);
        let props: Vec<&str> = el.rules.iter().map(|r| r.property.as_str()).collect();
        assert_eq!(
            props,
            vec!["color", "margin"],
            "UA, derived and disabled declarations are left out"
        );
        assert!(
            el.computed
                .contains(&("color".into(), "rgb(255, 0, 0)".into()))
        );
        assert!(el.computed.contains(&("font-size".into(), "16px".into())));
        assert!(!el.computed.iter().any(|(k, _)| k == "z-index"));
        assert_eq!(
            el.bounds,
            Some(Rect {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 30.0
            })
        );
        let text = el.to_agent_text();
        assert!(text.starts_with("<<<page-data"));
    }

    #[tokio::test]
    async fn selector_falls_back_to_testid_and_path() {
        let mut t = GuardedTarget::new(picker_target());
        let Ok(b) = pick_element(&mut t, 11, "u", None).await else {
            panic!()
        };
        assert_eq!(b.selector.as_deref(), Some("[data-testid=\"go\"]"));
        let Ok(p) = pick_element(&mut t, 8, "u", None).await else {
            panic!()
        };
        assert_eq!(p.selector.as_deref(), Some("#login > input:nth-of-type(2)"));
        // Duplicate ids are not unique; the path goes up to the root.
        let Ok(d) = pick_element(&mut t, 14, "u", None).await else {
            panic!()
        };
        assert_eq!(
            d.selector.as_deref(),
            Some("html > body > div:nth-of-type(2) > span:nth-of-type(2)")
        );
        // Both divs share the same class.
        let Ok(first) = pick_element(&mut t, 4, "u", None).await else {
            panic!()
        };
        assert_eq!(
            first.selector.as_deref(),
            Some("html > body > div:nth-of-type(1)")
        );
        let r = Redactor::new(
            navak_redact::Rules::empty(),
            navak_redact::KnownSecrets::from_values(["hidden"]),
            navak_redact::Lang::En,
        );
        let Ok(featured) = pick_element(&mut t, 13, "u", Some(&r)).await else {
            panic!()
        };
        assert_eq!(
            featured.selector.as_deref(),
            Some("html > body > div:nth-of-type(2) > span.featured")
        );
    }

    #[tokio::test]
    async fn long_markup_is_cut_and_marked() {
        let big = "🟢".repeat(MAX_HTML_BYTES);
        let doc = json!({ "root": { "nodeId": 1, "backendNodeId": 1, "nodeType": 1, "nodeName": "DIV", "localName": "div", "attributes": [], "children": [
            { "nodeId": 2, "backendNodeId": 2, "nodeType": 3, "nodeName": "#text", "nodeValue": big } ] } });
        let mut t = GuardedTarget::new(FakeTarget::default().on("DOM.getDocument", doc));
        let Ok(el) = pick_element(&mut t, 1, "u", None).await else {
            panic!()
        };
        assert!(el.html_truncated);
        assert!(el.html.len() <= MAX_HTML_BYTES);
        assert!(el.html.ends_with("<!-- truncated -->"));
    }

    #[tokio::test]
    async fn picked_element_masks_known_values_in_markup_url_selector_and_styles() {
        let id = "fixture-private-id";
        let text = "fixture<private>&value";
        let r = Redactor::new(
            navak_redact::Rules::empty(),
            navak_redact::KnownSecrets::from_values([id, text]),
            navak_redact::Lang::En,
        );
        let label = r.redact(id).text;
        let root = el(1, "form", &["id", id, "title", text], vec![txt(2, text)]);
        let property = format!("--{id}");
        let target = FakeTarget::default()
            .on("DOM.getDocument", json!({ "root": root }))
            .on(
                "CSS.getMatchedStylesForNode",
                json!({ "matchedCSSRules": [{
                    "rule": { "selectorList": { "text": format!("#{id}") }, "style": {
                        "cssProperties": [{ "name": property, "value": text, "text": "declared" }]
                    }}
                }]}),
            )
            .on(
                "CSS.getComputedStyleForNode",
                json!({
                    "computedStyle": [{ "name": property, "value": text }]
                }),
            );
        let mut t = GuardedTarget::new(target);
        let Ok(el) = pick_element(&mut t, 1, &format!("https://example.test/{id}"), Some(&r)).await
        else {
            panic!("failed to pick fixture form");
        };
        assert_eq!(el.url, format!("https://example.test/{label}"));
        assert_eq!(el.selector.as_deref(), Some("form"));
        assert_eq!(
            el.html,
            format!("<form id=\"{label}\" title=\"{label}\">{label}</form>")
        );
        assert_eq!(
            el.rules,
            vec![CssDeclaration {
                selector: format!("#{label}"),
                property: format!("--{label}"),
                value: label.clone()
            }]
        );
        assert_eq!(el.computed, vec![(format!("--{label}"), label)]);
    }

    #[tokio::test]
    async fn css_failure_still_gives_attachment_and_rules_are_capped() {
        let mut t = GuardedTarget::new(picker_target().fail(
            "CSS.getMatchedStylesForNode",
            CdpError::Protocol {
                code: -32601,
                message: "no CSS".into(),
            },
        ));
        let Ok(el) = pick_element(&mut t, 6, "u", None).await else {
            panic!()
        };
        assert!(!el.styles_available);
        assert!(el.rules.is_empty());
        assert!(el.to_agent_text().contains("styles: not available"));

        let props: Vec<Value> = (0..50)
            .map(|i| json!({ "name": format!("--v{i}"), "value": "1", "text": "x" }))
            .collect();
        let mut t = GuardedTarget::new(picker_target().on(
            "CSS.getMatchedStylesForNode",
            json!({ "inlineStyle": { "cssProperties": props }, "matchedCSSRules": [] }),
        ));
        let Ok(el) = pick_element(&mut t, 6, "u", None).await else {
            panic!()
        };
        assert_eq!(el.rules.len(), MAX_RULES);
    }

    #[tokio::test]
    async fn generated_attachment_bounds_url_selectors_and_style_payload() -> Result<(), ToolError>
    {
        let huge_id = "a".repeat(4096);
        let huge_url = "🌍".repeat(6000);
        let repeated = "🎨".repeat(1024);
        let root = el(1, "div", &["id", &huge_id], vec![]);
        let rule = json!({ "rule": {
            "selectorList": { "text": repeated },
            "style": { "cssProperties": [{ "name": "color", "value": repeated, "text": "present" }] }
        }});
        let computed = json!({ "name": "width", "value": repeated });
        let t = FakeTarget::default()
            .on("DOM.getDocument", json!({ "root": root }))
            .on(
                "CSS.getMatchedStylesForNode",
                json!({ "inlineStyle": { "cssProperties": [{"name": "margin", "value": repeated, "text": "present"}] }, "matchedCSSRules": vec![rule; 40] }),
            )
            .on(
                "CSS.getComputedStyleForNode",
                json!({ "computedStyle": vec![computed; 200] }),
            );
        let attachment = pick_element(&mut GuardedTarget::new(t), 1, &huge_url, None).await?;
        assert_eq!(attachment.selector.as_deref(), Some("div"));
        assert!(attachment.url.len() <= 2048 && attachment.url.ends_with('…'));
        assert!(!attachment.rules.is_empty());
        assert!(
            attachment
                .rules
                .iter()
                .all(|r| r.selector.len() <= 1024 && r.value.len() <= 512)
        );
        assert_eq!(attachment.computed.len(), 1);
        assert!(attachment.computed[0].1.len() <= 512);
        let bytes: usize = attachment
            .rules
            .iter()
            .map(|r| r.selector.len() + r.property.len() + r.value.len())
            .sum();
        assert!(bytes + attachment.computed[0].0.len() + attachment.computed[0].1.len() <= 8192);
        assert!(serde_json::to_vec(&attachment).is_ok_and(|json| json.len() < 96 * 1024));
        Ok(())
    }

    #[tokio::test]
    async fn markup_and_fields_mask_whole_matches_at_size_boundaries() -> Result<(), ToolError> {
        let secret = "boundary-private-fixture";
        let r = Redactor::new(
            navak_redact::Rules::empty(),
            navak_redact::KnownSecrets::from_values([secret]),
            navak_redact::Lang::En,
        );
        // The selected markup contains adjacent text nodes; neither node matches alone.
        let prefix = "a".repeat(4068);
        let root = el(
            1,
            "div",
            &[],
            vec![
                txt(2, &format!("{prefix}boundary-private")),
                txt(3, "-fixture trailing text"),
            ],
        );
        let value = format!("{}{}", "v".repeat(501), secret);
        let t = FakeTarget::default()
            .on("DOM.getDocument", json!({ "root": root }))
            .on(
                "CSS.getMatchedStylesForNode",
                json!({"inlineStyle": {
                    "cssProperties": [{ "name": "color", "value": value, "text": "present" }]
                }}),
            );
        let attachment =
            pick_element(&mut GuardedTarget::new(t), 1, &"u".repeat(20_000), Some(&r)).await?;
        assert_eq!(attachment.url, MASK);
        assert!(attachment.html_truncated && attachment.html.ends_with(TRUNCATION_MARKER));
        assert!(!attachment.html.contains("boundary"));
        assert!(
            attachment.rules[0].value.len() <= 512
                && !attachment.rules[0].value.contains("boundary")
        );

        // Skipping a huge raw component cannot release a secret split across its boundary.
        let root = el(
            1,
            "div",
            &[],
            vec![
                txt(2, "boundary-private"),
                txt(3, &format!("-fixture{}", "x".repeat(20_000))),
            ],
        );
        let t = FakeTarget::default().on("DOM.getDocument", json!({ "root": root }));
        let attachment = pick_element(&mut GuardedTarget::new(t), 1, "", Some(&r)).await?;
        assert!(attachment.html_truncated);
        assert_eq!(attachment.html, TRUNCATION_MARKER);
        Ok(())
    }

    #[test]
    fn secrets_are_redacted_when_a_redactor_is_given() {
        let Ok(rules) = navak_redact::Rules::builtin() else {
            panic!()
        };
        let known = navak_redact::KnownSecrets::from_values(["known-secret-value-123456"]);
        let r = Redactor::new(rules, known, navak_redact::Lang::En);
        let doc = json!({ "root": { "nodeId": 1, "backendNodeId": 1, "nodeType": 1, "nodeName": "P", "localName": "p", "attributes": [], "children": [
            { "nodeId": 2, "backendNodeId": 2, "nodeType": 3, "nodeName": "#text", "nodeValue": "key known-secret-value-123456" } ] } });
        let mut t = GuardedTarget::new(FakeTarget::default().on("DOM.getDocument", doc));
        let rt = tokio::runtime::Builder::new_current_thread().build();
        let Ok(rt) = rt else { panic!() };
        let Ok(el) = rt.block_on(pick_element(&mut t, 1, "u", Some(&r))) else {
            panic!()
        };
        assert!(!el.html.contains("known-secret-value-123456"));
    }
}
