//! Validate the completeness, identity and supported sources of a Chromium DOM snapshot.
use super::{Check, invalid};
use crate::picker::Rect;
use serde::Deserialize;
use std::collections::BTreeSet;
const MAX_NODES: usize = 16_384;
const MAX_STRINGS: usize = 32_768;
pub(super) const MAX_TEXT: usize = 2 * 1024 * 1024;
const MAX_BOXES: usize = 32_768;
#[derive(Deserialize)]
pub(super) struct Snapshot {
    pub(super) strings: Vec<String>,
    pub(super) documents: Vec<Document>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Document {
    #[serde(rename = "documentURL")]
    pub(super) url: usize,
    pub(super) frame_id: usize,
    pub(super) nodes: Nodes,
    pub(super) layout: Layout,
    pub(super) text_boxes: TextBoxes,
    pub(super) scroll_offset_x: f64,
    pub(super) scroll_offset_y: f64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Nodes {
    pub(super) parent_index: Vec<i32>,
    pub(super) node_type: Vec<i32>,
    pub(super) node_name: Vec<usize>,
    pub(super) node_value: Vec<i32>,
    pub(super) attributes: Vec<Vec<usize>>,
    pub(super) backend_node_id: Vec<i64>,
    pub(super) input_value: Sparse,
    pub(super) text_value: Sparse,
    pub(super) content_document_index: Sparse,
    pub(super) pseudo_type: Sparse,
}
#[derive(Deserialize)]
pub(super) struct Sparse {
    pub(super) index: Vec<usize>,
    pub(super) value: Vec<usize>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Layout {
    pub(super) node_index: Vec<usize>,
    pub(super) bounds: Vec<[f64; 4]>,
    pub(super) styles: Vec<Vec<usize>>,
    pub(super) text: Vec<i32>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TextBoxes {
    pub(super) layout_index: Vec<usize>,
    pub(super) bounds: Vec<[f64; 4]>,
    pub(super) start: Vec<usize>,
    pub(super) length: Vec<usize>,
}

#[derive(PartialEq)]
pub(super) struct Observed(pub(super) BTreeSet<i64>);

pub(super) struct Frames<'a> {
    pub(super) root: &'a str,
    pub(super) ids: BTreeSet<&'a str>,
    pub(super) documents: Vec<(String, String, String)>,
}

pub(super) fn frames<'a>(tree: &'a serde_json::Value, url: &str) -> Check<Frames<'a>> {
    let tree = &tree["frameTree"];
    if tree["frame"]["url"].as_str() != Some(url) {
        return Err(invalid());
    }
    let mut todo = vec![tree];
    let mut ids = BTreeSet::new();
    let mut documents = Vec::new();
    while let Some(t) = todo.pop() {
        let id = t["frame"]["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or_else(invalid)?;
        let loader = t["frame"]["loaderId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or_else(invalid)?;
        let address = t["frame"]["url"]
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= 8192)
            .ok_or_else(invalid)?;
        documents.push((id.to_owned(), loader.to_owned(), address.to_owned()));
        if !ids.insert(id) || ids.len() > 32 || t["frame"]["mimeType"].as_str() != Some("text/html")
        {
            return Err(invalid());
        }
        if let Some(children) = t.get("childFrames") {
            let children = children.as_array().ok_or_else(invalid)?;
            if children.len() > 32 {
                return Err(invalid());
            }
            todo.extend(children);
        }
    }
    let root = tree["frame"]["id"].as_str().ok_or_else(invalid)?;
    documents.sort();
    Ok(Frames {
        root,
        ids,
        documents,
    })
}

impl Sparse {
    fn check(&self, nodes: usize, values: usize) -> Check<()> {
        if self.index.len() != self.value.len()
            || self.index.windows(2).any(|w| w[0] >= w[1])
            || self.index.iter().any(|i| *i >= nodes)
            || self.value.iter().any(|v| *v >= values)
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub(super) fn at(&self, node: usize) -> Option<usize> {
        self.index.binary_search(&node).ok().map(|i| self.value[i])
    }
}

impl Snapshot {
    pub(super) fn read(
        value: serde_json::Value,
        url: &str,
        frames: &Frames<'_>,
        viewport: Rect,
        observed: &Observed,
    ) -> Check<Self> {
        budget(&value, &mut 1_000_000, &mut (2 * MAX_TEXT), 0)?;
        let s: Snapshot = serde_json::from_value(value).map_err(|_| invalid())?;
        if s.documents.is_empty()
            || s.documents.len() > 32
            || s.strings.len() >= MAX_STRINGS
            || s.strings
                .iter()
                .try_fold(0usize, |n, t| n.checked_add(t.len()))
                .is_none_or(|bytes| bytes >= MAX_TEXT)
        {
            return Err(invalid());
        }
        let text = |i: usize| s.strings.get(i).map(String::as_str).ok_or_else(invalid);
        let snapshot_ids = s
            .documents
            .iter()
            .map(|doc| text(doc.frame_id))
            .collect::<Check<BTreeSet<_>>>()?;
        if snapshot_ids != frames.ids || snapshot_ids.len() != s.documents.len() {
            return Err(invalid());
        }
        let mut count = 0usize;
        let mut layout_count = 0usize;
        let mut text_box_count = 0usize;
        let mut links = vec![false; s.documents.len()];
        links[0] = true;
        for (di, doc) in s.documents.iter().enumerate() {
            let frame_id = text(doc.frame_id)?;
            let url = text(doc.url)?;
            if !frames
                .documents
                .iter()
                .any(|(id, _, address)| id == frame_id && address == url)
            {
                return Err(invalid());
            }
            let n = &doc.nodes;
            let size = n.parent_index.len();
            count = count.checked_add(size).ok_or_else(invalid)?;
            let l = &doc.layout;
            let tb = &doc.text_boxes;
            layout_count += l.node_index.len();
            text_box_count += tb.layout_index.len();
            if size == 0
                || count >= MAX_NODES
                || layout_count >= MAX_NODES
                || text_box_count >= MAX_BOXES
                || [
                    n.node_type.len(),
                    n.node_name.len(),
                    n.node_value.len(),
                    n.attributes.len(),
                    n.backend_node_id.len(),
                ]
                .iter()
                .any(|k| *k != size)
                || [l.styles.len(), l.text.len(), l.bounds.len()]
                    .iter()
                    .any(|k| *k != l.node_index.len())
                || [tb.start.len(), tb.length.len(), tb.bounds.len()]
                    .iter()
                    .any(|k| *k != tb.layout_index.len())
            {
                return Err(invalid());
            }
            n.content_document_index.check(size, s.documents.len())?;
            // Even a child whose rectangle is fully covered may be allowed to alter
            // its parent. Accept only inspected, passive document trees.
            for (node, &name_id) in n.node_name.iter().enumerate() {
                let tag = text(name_id)?;
                let attrs = &n.attributes[node];
                if attrs.len() >= 256 || !attrs.len().is_multiple_of(2) {
                    return Err(invalid());
                }
                let mut typ = None;
                for pair in attrs.as_chunks::<2>().0 {
                    let key = text(pair[0])?;
                    let val = text(pair[1])?;
                    if key
                        .get(..2)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("on"))
                    {
                        return Err(invalid());
                    }
                    if key.eq_ignore_ascii_case("type") {
                        typ = Some(val);
                    }
                    if tag.eq_ignore_ascii_case("link")
                        && key.eq_ignore_ascii_case("rel")
                        && val
                            .split_ascii_whitespace()
                            .any(|v| v.eq_ignore_ascii_case("stylesheet"))
                    {
                        return Err(invalid());
                    }
                }
                if tag.eq_ignore_ascii_case("script")
                    && !matches!(typ, Some("application/json" | "application/ld+json"))
                {
                    return Err(invalid());
                }
                if matches!(
                    tag.to_ascii_uppercase().as_str(),
                    "OBJECT" | "EMBED" | "SVG" | "MATH"
                ) {
                    return Err(invalid());
                }
                if matches!(tag, "IFRAME" | "FRAME") && n.content_document_index.at(node).is_none()
                {
                    return Err(invalid());
                }
            }
            for (&node, &child) in n
                .content_document_index
                .index
                .iter()
                .zip(&n.content_document_index.value)
            {
                if child <= di
                    || links[child]
                    || !matches!(
                        text(n.node_name[node])?,
                        "IFRAME" | "FRAME" | "OBJECT" | "EMBED"
                    )
                {
                    return Err(invalid());
                }
                links[child] = true;
            }
        }
        if links.contains(&false) {
            return Err(invalid());
        }
        let doc = &s.documents[0];
        if text(doc.url)? != url
            || text(doc.frame_id)? != frames.root
            || (doc.scroll_offset_x - viewport.x).abs() > 0.5
            || (doc.scroll_offset_y - viewport.y).abs() > 0.5
        {
            return Err(invalid());
        }
        let n = &doc.nodes;
        let size = n.parent_index.len();
        for kind in [&n.input_value, &n.text_value, &n.pseudo_type] {
            kind.check(size, s.strings.len())?;
        }
        let ids: BTreeSet<_> = n.backend_node_id.iter().copied().collect();
        let mut exposed = BTreeSet::new();
        for (i, &id) in n.backend_node_id.iter().enumerate() {
            let include = match n.node_type[i] {
                1 | 9 => true,
                3 if n.node_value[i] >= 0 => !text(n.node_value[i] as usize)?.trim().is_empty(),
                _ => false,
            };
            if include {
                exposed.insert(id);
            }
        }
        if ids.len() != size
            || ids.first().is_none_or(|id| *id <= 0)
            || exposed != observed.0
            || !n.pseudo_type.index.is_empty()
            || !n
                .node_name
                .iter()
                .any(|i| s.strings.get(*i).is_some_and(|name| name == "HTML"))
        {
            return Err(invalid());
        }
        Ok(s)
    }
}
// Validate the complete response before deserializing its parallel arrays. Limits refuse
// the frame. A missing suffix cannot be interpreted as a page without a private field.
fn budget(v: &serde_json::Value, left: &mut usize, bytes: &mut usize, depth: usize) -> Check<()> {
    if *left <= 1 || depth > 64 {
        return Err(invalid());
    }
    *left -= 1;
    match v {
        serde_json::Value::String(s) => {
            *bytes = bytes
                .checked_sub(s.len())
                .filter(|n| *n > 0)
                .ok_or_else(invalid)?;
        }
        serde_json::Value::Array(a) => {
            if a.len() >= *left {
                return Err(invalid());
            }
            for x in a {
                budget(x, left, bytes, depth + 1)?;
            }
        }
        serde_json::Value::Object(o) => {
            if o.len() >= *left {
                return Err(invalid());
            }
            for (k, x) in o {
                *bytes = bytes.checked_sub(k.len()).ok_or_else(invalid)?;
                budget(x, left, bytes, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn observed(tree: &serde_json::Value, url: &str) -> Check<Observed> {
    budget(tree, &mut 250_000, &mut (2 * MAX_TEXT), 0)?;
    let root = &tree["root"];
    if root["nodeType"].as_u64() != Some(9)
        || root["documentURL"].as_str() != Some(url)
        || root["nodeId"].as_i64().is_none_or(|id| id <= 0)
    {
        return Err(invalid());
    }
    let mut ids = BTreeSet::new();
    let mut todo = vec![root];
    let mut seen = 0usize;
    while let Some(node) = todo.pop() {
        seen += 1;
        if seen >= MAX_NODES {
            return Err(invalid());
        }
        let tag = node["nodeName"].as_str().ok_or_else(invalid)?;
        let kind = node["nodeType"].as_u64().ok_or_else(invalid)?;
        let id = node["backendNodeId"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(invalid)?;
        if (kind == 1
            || kind == 9
            || (kind == 3
                && node["nodeValue"]
                    .as_str()
                    .is_some_and(|v| !v.trim().is_empty())))
            && !ids.insert(id)
        {
            return Err(invalid());
        }
        if let Some(count) = node.get("childNodeCount") {
            let n = count.as_u64().ok_or_else(invalid)?;
            let children = node.get("children").and_then(serde_json::Value::as_array);
            if children.map_or(0, Vec::len) as u64 != n {
                return Err(invalid());
            }
        }
        if let Some(children) = node.get("children").and_then(serde_json::Value::as_array) {
            todo.extend(children);
        }
        if let Some(roots) = node
            .get("shadowRoots")
            .and_then(serde_json::Value::as_array)
        {
            // Chromium omits its own input widget internals from DOMSnapshot. The
            // native control itself is represented; author shadow surfaces are refused.
            if roots
                .iter()
                .any(|r| r["shadowRootType"].as_str() != Some("user-agent"))
                || (!roots.is_empty()
                    && !matches!(tag, "INPUT" | "TEXTAREA" | "SELECT" | "VIDEO" | "AUDIO"))
            {
                return Err(invalid());
            }
        }
    }
    Ok(Observed(ids))
}
