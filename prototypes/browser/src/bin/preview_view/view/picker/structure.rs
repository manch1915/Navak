//! Projection of the ordinary-child lists Chromium sends for a single inspected node.
use std::collections::{HashMap, HashSet};

use crate::wire::Element;
use serde::Deserialize;

pub(super) const ROOT_LIMIT: usize = 16 * 1024;
pub(super) const PUSH_LIMIT: usize = 128;
const EVENT_LIMIT: usize = 64 * 1024;
const TOTAL_LIMIT: usize = 256 * 1024;
const MAX_BATCHES: usize = 32;
const MAX_NODES: usize = 2048;
const MAX_LEVEL: usize = 32;
// Non-light descendants such as contentDocument and shadowRoots are never deserialized.
// The graph keeps static tags and one privacy flag. The ancestry pass skips attribute values.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node<'a> {
    node_id: u32,
    backend_node_id: u32,
    parent_id: Option<u32>,
    node_type: u16,
    local_name: &'a str,
    #[serde(default)]
    attributes: super::attributes::Attributes<false>,
    child_node_count: Option<usize>,
    #[serde(borrow)]
    children: Option<Vec<Node<'a>>>,
    pseudo_type: Option<serde::de::IgnoredAny>,
    shadow_root_type: Option<serde::de::IgnoredAny>,
    frame_id: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Document<'a> {
    #[serde(borrow)]
    root: Node<'a>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChildList<'a> {
    parent_id: u32,
    #[serde(borrow)]
    nodes: Vec<Node<'a>>,
}

#[derive(PartialEq)]
enum Kind {
    Document,
    Element(&'static str),
    Frame,
    Other,
}
struct Entry {
    backend: u32,
    parent: u32,
    index: usize,
    level: usize,
    kind: Kind,
    count: Option<usize>,
    populated: bool,
    public_names: bool,
    first: Option<u32>,
}

pub(super) struct Ancestry {
    root: u32,
    nodes: HashMap<u32, Entry>,
    backend_ids: HashSet<u32>,
    bytes: usize,
    batches: usize,
}

impl Ancestry {
    pub(super) fn root(json: &str) -> Option<Self> {
        if json.len() > ROOT_LIMIT {
            return None;
        }
        let Document { root } = serde_json::from_str(json).ok()?;
        if root.node_type != 9 || root.parent_id.unwrap_or(0) != 0 {
            return None;
        }
        let mut graph = Self {
            root: root.node_id,
            nodes: HashMap::new(),
            backend_ids: HashSet::new(),
            bytes: json.len() + PUSH_LIMIT,
            batches: 0,
        };
        graph.insert(root, 0, 0, 0)?;
        Some(graph)
    }

    pub(super) fn event_limit(&self) -> usize {
        if self.batches == MAX_BATCHES {
            return 0;
        }
        EVENT_LIMIT.min(TOTAL_LIMIT.saturating_sub(self.bytes))
    }

    pub(super) fn record(&mut self, json: &str) -> Option<()> {
        if json.is_empty() || json.len() > self.event_limit() {
            return None;
        }
        self.bytes += json.len();
        self.batches += 1;
        let ChildList { parent_id, nodes } = serde_json::from_str(json).ok()?;
        let level = self.nodes.get(&parent_id)?.level + 1;
        self.children(parent_id, nodes, level)
    }

    fn children(&mut self, parent: u32, nodes: Vec<Node<'_>>, level: usize) -> Option<()> {
        let owner = self.nodes.get_mut(&parent)?;
        // A pushed list must be complete and ordered. A detached subtree has parentId 0.
        if owner.populated
            || owner.count != Some(nodes.len())
            || level > MAX_LEVEL
            || !matches!(owner.kind, Kind::Document | Kind::Element(_))
        {
            return None;
        }
        owner.populated = true;
        owner.first = nodes.first().map(|node| node.node_id);
        let document = parent == self.root;
        let mut index = 0;
        for node in nodes {
            if node.node_type == 1 {
                index += 1;
                if document && (index != 1 || node.local_name != "html") {
                    return None;
                }
            }
            self.insert(node, parent, index, level)?;
        }
        (!document || index == 1).then_some(())
    }

    fn insert(&mut self, node: Node<'_>, parent: u32, index: usize, level: usize) -> Option<()> {
        let id = node.node_id;
        if id == 0
            || node.backend_node_id == 0
            || self.nodes.len() == MAX_NODES
            || node.parent_id.is_some_and(|p| p != parent)
            || node.pseudo_type.is_some()
            || node.shadow_root_type.is_some()
            || self.nodes.contains_key(&id)
            || !self.backend_ids.insert(node.backend_node_id)
        {
            return None;
        }
        let kind = match node.node_type {
            9 if parent == 0 && id == self.root => Kind::Document,
            9 | 11 => return None,
            // WebView2 labels the top-level HTML element with its own frame ID.
            // children() has already required a single HTML element under this document.
            1 if (node.frame_id.is_some() && parent != self.root)
                || matches!(
                    node.local_name,
                    "iframe" | "frame" | "embed" | "object" | "fencedframe" | "template"
                ) =>
            {
                Kind::Frame
            }
            1 => Kind::Element(crate::fragment::known_tag(node.local_name).unwrap_or("element")),
            _ => Kind::Other,
        };
        let public_names = self.nodes.get(&parent).is_none_or(|p| p.public_names)
            && !matches!(
                node.local_name,
                "input"
                    | "form"
                    | "label"
                    | "textarea"
                    | "select"
                    | "option"
                    | "output"
                    | "script"
                    | "style"
            )
            && !node.attributes.private;
        let ordinary = matches!(kind, Kind::Document | Kind::Element(_));
        self.nodes.insert(
            id,
            Entry {
                backend: node.backend_node_id,
                parent,
                index,
                level,
                kind,
                count: node.child_node_count,
                populated: false,
                public_names,
                first: None,
            },
        );
        if ordinary && let Some(children) = node.children {
            self.children(id, children, level + 1)?;
        }
        Some(())
    }

    pub(super) fn detail_context(&self, front: u32, backend: u32) -> super::details::Selected {
        let selected = &self.nodes[&front];
        let nth_type = matches!(selected.kind, Kind::Element(tag) if tag != "element").then(|| {
            self.nodes
                .values()
                .filter(|n| {
                    n.parent == selected.parent
                        && n.kind == selected.kind
                        && n.index <= selected.index
                })
                .count()
        });
        super::details::Selected {
            root: self.root,
            front,
            backend,
            nth_type,
            public_names: selected.public_names,
        }
    }

    pub(super) fn knows(&self, id: u32) -> bool {
        self.nodes.contains_key(&id)
    }
    pub(super) fn selected(&self, front: u32, backend: u32) -> Option<Element> {
        use std::fmt::Write;
        let mut node = self.nodes.get(&front)?;
        let Kind::Element(tag) = node.kind else {
            return None;
        };
        if node.backend != backend {
            return None;
        }
        let inner = crate::fragment::layout_tag(tag).then(|| self.inner(node));
        let mut steps = Vec::new();
        while node.parent != self.root {
            if steps.len() >= MAX_LEVEL - 1 || !matches!(node.kind, Kind::Element(_)) {
                return None;
            }
            steps.push(node.index);
            node = self.nodes.get(&node.parent)?;
        }
        if node.kind != Kind::Element("html") {
            return None;
        }
        let mut selector = String::from(":root");
        for index in steps.into_iter().rev() {
            write!(selector, " > :nth-child({index})").ok()?;
        }
        (selector.len() <= 512).then_some(Element {
            tag,
            selector,
            inner,
            details: None,
        })
    }

    // Only use the child list Chromium already supplied for this gesture. Nothing here
    // requests child contents, attributes, text, or another document.
    fn inner(&self, selected: &Entry) -> String {
        if selected.count == Some(0) {
            return String::new();
        }
        if let Some(first) = selected.first.and_then(|id| self.nodes.get(&id))
            && let Kind::Element(tag) = first.kind
            && crate::fragment::layout_tag(tag)
        {
            if selected.count == Some(1) && first.count == Some(0) {
                return format!("<{tag}></{tag}>");
            }
            return format!("<{tag}>…");
        }
        "…".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn node(id: u32, kind: u16, tag: &str, count: usize) -> Value {
        json!({"nodeId":id,"backendNodeId":id+100,"nodeType":kind,"localName":tag,"childNodeCount":count})
    }
    fn root(count: usize) -> Ancestry {
        Ancestry::root(&json!({"root":node(1,9,"",count)}).to_string()).unwrap()
    }
    fn batch(parent: u32, nodes: Vec<Value>) -> String {
        json!({"parentId":parent,"nodes":nodes}).to_string()
    }
    fn sample(children: usize) -> Ancestry {
        let mut g = root(2);
        g.record(&batch(1, vec![node(8, 10, "", 0), node(2, 1, "html", 1)]))
            .unwrap();
        g.record(&batch(2, vec![node(3, 1, "body", children)]))
            .unwrap();
        g
    }
    #[test]
    fn only_ordered_light_element_siblings_determine_the_selector() {
        let mut g = sample(5);
        let mut frame = node(5, 1, "iframe", 0);
        frame["contentDocument"] = node(71, 9, "", 2);
        let mut picked = node(7, 1, "custom-sensitive-name", 1);
        picked["attributes"] = json!(["id", "sensitive", "style", "private", "value", "password"]);
        picked["shadowRoots"] = json!([node(72, 11, "", 4)]);
        // Chromium can inline a single text child even when sending a shallow node.
        picked["children"] = json!([node(73, 3, "", 0)]);
        g.record(&batch(
            3,
            vec![
                node(4, 8, "", 0),
                frame,
                node(6, 3, "", 0),
                picked,
                node(9, 1, "input", 0),
            ],
        ))
        .unwrap();
        let chosen = g.selected(7, 107).unwrap();
        assert_eq!(
            serde_json::to_value(chosen).unwrap(),
            json!({"tag":"element","selector":":root > :nth-child(1) > :nth-child(2)"})
        );
        assert_eq!(
            g.selected(9, 109).unwrap().selector,
            ":root > :nth-child(1) > :nth-child(3)"
        );
        for (front, back) in [(5, 105), (7, 108), (71, 171), (72, 172), (73, 173)] {
            assert!(g.selected(front, back).is_none());
        }
    }
    #[test]
    fn clicked_layout_only_shows_the_first_observed_layout_child_and_marks_omissions() {
        for (count, children, inner) in [
            (0, Some(vec![]), ""),
            (2, None, "…"),
            (
                1,
                Some(vec![node(6, 1, "section", 0)]),
                "<section></section>",
            ),
            (1, Some(vec![node(6, 1, "section", 2)]), "<section>…"),
            (
                2,
                Some(vec![node(6, 1, "p", 0), node(7, 1, "div", 0)]),
                "<p>…",
            ),
            (1, Some(vec![node(6, 1, "textarea", 0)]), "…"),
            (1, Some(vec![node(6, 3, "", 0)]), "…"),
        ] {
            let mut graph = sample(1);
            let mut selected = node(4, 1, "main", count);
            selected["attributes"] = json!(["title", "fixture label"]);
            if let Some(children) = children {
                selected["children"] = json!(children);
            }
            graph.record(&batch(3, vec![selected])).unwrap();
            let pick = graph.selected(4, 104).unwrap();
            assert_eq!(pick.inner.as_deref(), Some(inner));
            assert!(
                !serde_json::to_string(&pick)
                    .unwrap()
                    .contains("fixture label")
            );
        }
    }

    #[test]
    fn incomplete_duplicate_detached_and_non_light_batches_fail_closed() {
        let mut duplicate_backend = node(5, 1, "div", 0);
        duplicate_backend["backendNodeId"] = json!(104);
        let mut wrong_parent = node(4, 1, "div", 0);
        wrong_parent["parentId"] = json!(2);
        let mut pseudo = node(4, 1, "div", 0);
        pseudo["pseudoType"] = json!("before");
        for invalid in [
            batch(3, vec![node(4, 1, "a", 0)]),
            batch(3, vec![node(4, 1, "a", 0), node(4, 1, "b", 0)]),
            batch(3, vec![node(4, 1, "a", 0), duplicate_backend]),
            batch(3, vec![wrong_parent, node(5, 1, "p", 0)]),
            batch(3, vec![pseudo, node(5, 1, "p", 0)]),
            batch(3, vec![node(4, 11, "", 0), node(5, 1, "p", 0)]),
            batch(0, vec![node(4, 1, "a", 0)]),
            batch(999, vec![node(4, 1, "a", 0)]),
            batch(1, vec![node(6, 10, "", 0), node(7, 1, "html", 0)]),
        ] {
            assert!(sample(2).record(&invalid).is_none());
        }
        let mut g = sample(1);
        g.record(&batch(3, vec![node(4, 1, "iframe", 1)])).unwrap();
        assert!(g.record(&batch(4, vec![node(5, 1, "input", 0)])).is_none());
    }
    #[test]
    fn event_and_aggregate_byte_limits_apply_to_valid_child_lists() {
        let mut g = root(1);
        let padded = |parent: u32, id: u32, name: &str, len: usize| {
            let mut s = batch(parent, vec![node(id, 1, name, 1)]);
            s.extend(std::iter::repeat_n(' ', len - s.len()));
            s
        };
        assert!(
            root(1)
                .record(&padded(1, 2, "html", EVENT_LIMIT + 1))
                .is_none()
        );
        g.record(&padded(1, 2, "html", EVENT_LIMIT)).unwrap();
        g.record(&padded(2, 3, "body", EVENT_LIMIT)).unwrap();
        g.record(&padded(3, 4, "main", EVENT_LIMIT)).unwrap();
        let left = g.event_limit();
        assert!(left < EVENT_LIMIT);
        assert!(g.record(&padded(4, 5, "div", left + 1)).is_none());
        g.record(&padded(4, 5, "div", left)).unwrap();
        assert_eq!(g.event_limit(), 0);
    }
    #[test]
    fn total_nodes_and_batches_are_bounded_across_many_small_lists() {
        let mut g = root(1);
        let layer = (0..4).map(|i| node(3 + i, 1, "div", 520)).collect();
        g.record(&batch(1, vec![node(2, 1, "html", 4)])).unwrap();
        g.record(&batch(2, layer)).unwrap();
        let leaves = |i: u32| {
            (0..520)
                .map(|n| node(1000 + i * 520 + n, 1, "span", 0))
                .collect()
        };
        for i in 0..3 {
            g.record(&batch(3 + i, leaves(i))).unwrap();
        }
        assert!(g.record(&batch(6, leaves(3))).is_none());
        let mut g = root(1);
        for i in 1..=MAX_BATCHES as u32 {
            g.record(&batch(
                i,
                vec![node(i + 1, 1, if i == 1 { "html" } else { "div" }, 1)],
            ))
            .unwrap();
        }
        assert!(g.selected(33, 133).is_some());
        assert_eq!(g.event_limit(), 0);
        assert!(g.record(&batch(33, vec![node(34, 1, "p", 0)])).is_none());
    }
}
