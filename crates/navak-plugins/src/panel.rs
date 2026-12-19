//! Declarative panels: a plugin describes a tree of a few node kinds, the window draws it with
//! its own components in its own theme. No plugin code runs in the window.
//!
//! WIT has no recursive types, so a plugin returns the tree flattened ([`RawPanel`]): a list
//! of nodes where node 0 is the root and children are referred to by index. [`PanelTree::
//! from_raw`] checks that list against [`PanelLimits`] and builds the tree. The index rules
//! make cycles and shared nodes impossible: every child index is larger than its parent's,
//! and every node but the root is the child of exactly one node.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::publishers::is_valid_id;

/// Limits on a panel tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelLimits {
    /// Most nodes.
    pub max_nodes: usize,
    /// Deepest nesting; the root is at depth 1.
    pub max_depth: usize,
    /// Most children of one list or row.
    pub max_children: usize,
    /// Longest single string (text, label, value), in bytes.
    pub max_string_bytes: usize,
    /// Most bytes of all strings together.
    pub max_text_bytes: usize,
}

impl PanelLimits {
    /// Limits for a side panel.
    pub const PANEL: Self = Self {
        max_nodes: 2_000,
        max_depth: 16,
        max_children: 500,
        max_string_bytes: 16 * 1024,
        max_text_bytes: 256 * 1024,
    };

    /// Limits for a tool card in the feed: smaller, there can be many of them.
    pub const TOOL_CARD: Self = Self {
        max_nodes: 200,
        max_depth: 8,
        max_children: 100,
        max_string_bytes: 8 * 1024,
        max_text_bytes: 32 * 1024,
    };
}

impl Default for PanelLimits {
    fn default() -> Self {
        Self::PANEL
    }
}

/// What a node is, as a plugin returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RawNodeKind {
    /// A paragraph of plain text.
    Text {
        /// The text.
        text: String,
    },
    /// A heading.
    Heading {
        /// The text.
        text: String,
    },
    /// Children stacked vertically.
    List,
    /// Children side by side.
    Row,
    /// A button; pressing it sends `action` and `payload` back to the plugin.
    Button {
        /// Action id, passed to `on-action`.
        action: String,
        /// The button text.
        label: String,
        /// Opaque data for the plugin.
        payload: String,
    },
    /// A one-line text field; its value comes back with the next action.
    Field(FieldNode),
    /// A horizontal rule.
    Divider,
}

/// A text field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldNode {
    /// Field id, unique in the panel.
    pub id: String,
    /// The label.
    pub label: String,
    /// The current value.
    pub value: String,
    /// Grey hint shown while empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
}

/// One node of a flattened tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawNode {
    /// What it is.
    #[serde(flatten)]
    pub kind: RawNodeKind,
    /// Indexes of its children; only lists and rows have any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<u32>,
}

impl RawNode {
    /// A node without children.
    pub fn leaf(kind: RawNodeKind) -> Self {
        Self {
            kind,
            children: Vec::new(),
        }
    }
}

/// A flattened tree as a plugin returns it; node 0 is the root.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RawPanel {
    /// The nodes.
    pub nodes: Vec<RawNode>,
}

/// A node of a checked tree: what the window draws.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    /// A paragraph of plain text.
    Text {
        /// The text.
        text: String,
    },
    /// A heading.
    Heading {
        /// The text.
        text: String,
    },
    /// Children stacked vertically.
    List {
        /// The children.
        children: Vec<Node>,
    },
    /// Children side by side.
    Row {
        /// The children.
        children: Vec<Node>,
    },
    /// A button.
    Button {
        /// Action id.
        action: String,
        /// The button text.
        label: String,
        /// Opaque data for the plugin.
        payload: String,
    },
    /// A one-line text field.
    Field(FieldNode),
    /// A horizontal rule.
    Divider,
}

/// A tree that passed [`PanelLimits`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelTree {
    /// The root node.
    pub root: Node,
    /// How many nodes it has.
    pub node_count: usize,
}

/// Why a tree was refused.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum PanelError {
    /// No nodes at all.
    #[error("panel has no nodes")]
    Empty,
    /// Past [`PanelLimits::max_nodes`].
    #[error("panel has {count} nodes, at most {max}")]
    TooManyNodes {
        /// Nodes returned.
        count: usize,
        /// The limit.
        max: usize,
    },
    /// Past [`PanelLimits::max_depth`].
    #[error("panel is nested deeper than {0}")]
    TooDeep(usize),
    /// Past [`PanelLimits::max_children`].
    #[error("node {0} has too many children")]
    TooManyChildren(usize),
    /// A string past [`PanelLimits::max_string_bytes`], or all strings past
    /// [`PanelLimits::max_text_bytes`].
    #[error("panel text is too long")]
    TextTooLong,
    /// A child index that is out of range, not after its parent, used twice, or given to a
    /// node that cannot have children; or a node no one refers to.
    #[error("node {node}: {reason}")]
    Structure {
        /// The node.
        node: usize,
        /// Which rule.
        reason: &'static str,
    },
    /// An action or field id breaks the id rule, or two fields share an id.
    #[error("node {node}: bad id {id:?}")]
    BadId {
        /// The node.
        node: usize,
        /// The id.
        id: String,
    },
}

impl PanelTree {
    /// Checks a flattened tree and builds it.
    ///
    /// # Errors
    /// The first limit or rule broken; see [`PanelError`].
    pub fn from_raw(raw: RawPanel, limits: &PanelLimits) -> Result<Self, PanelError> {
        let count = raw.nodes.len();
        if count == 0 {
            return Err(PanelError::Empty);
        }
        if count > limits.max_nodes {
            return Err(PanelError::TooManyNodes {
                count,
                max: limits.max_nodes,
            });
        }
        check_structure(&raw, limits)?;
        let mut content = ContentBudget::default();
        // Children always come after their parent, so building from the end sees every
        // child before its parent, without recursion.
        let mut built: Vec<Option<Node>> = vec![None; count];
        for (index, node) in raw.nodes.into_iter().enumerate().rev() {
            let mut take_children = || -> Result<Vec<Node>, PanelError> {
                node.children
                    .iter()
                    .map(|&c| {
                        built.get_mut(c as usize).and_then(Option::take).ok_or(
                            PanelError::Structure {
                                node: index,
                                reason: "child missing",
                            },
                        )
                    })
                    .collect()
            };
            let done = match node.kind {
                RawNodeKind::Text { text } => Node::Text { text },
                RawNodeKind::Heading { text } => Node::Heading { text },
                RawNodeKind::List => Node::List {
                    children: take_children()?,
                },
                RawNodeKind::Row => Node::Row {
                    children: take_children()?,
                },
                RawNodeKind::Button {
                    action,
                    label,
                    payload,
                } => Node::Button {
                    action,
                    label,
                    payload,
                },
                RawNodeKind::Field(f) => Node::Field(f),
                RawNodeKind::Divider => Node::Divider,
            };
            content.check(&done, index, limits)?;
            built[index] = Some(done);
        }
        let root = built
            .first_mut()
            .and_then(Option::take)
            .ok_or(PanelError::Empty)?;
        Ok(Self {
            root,
            node_count: count,
        })
    }
}

fn check_structure(raw: &RawPanel, limits: &PanelLimits) -> Result<(), PanelError> {
    let count = raw.nodes.len();
    let mut depth = vec![0usize; count];
    let mut has_parent = vec![false; count];
    depth[0] = 1;
    if limits.max_depth == 0 {
        return Err(PanelError::TooDeep(0));
    }
    for (index, node) in raw.nodes.iter().enumerate() {
        let structure = |reason| PanelError::Structure {
            node: index,
            reason,
        };
        if index > 0 && !has_parent[index] {
            return Err(structure("no parent refers to it"));
        }
        let can_have_children = matches!(node.kind, RawNodeKind::List | RawNodeKind::Row);
        if !node.children.is_empty() && !can_have_children {
            return Err(structure("only lists and rows have children"));
        }
        if node.children.len() > limits.max_children {
            return Err(PanelError::TooManyChildren(index));
        }
        for &child in &node.children {
            let child = child as usize;
            if child >= count {
                return Err(structure("child index out of range"));
            }
            if child <= index {
                return Err(structure("child must come after its parent"));
            }
            if has_parent[child] {
                return Err(structure("node has two parents"));
            }
            has_parent[child] = true;
            depth[child] = depth[index] + 1;
            if depth[child] > limits.max_depth {
                return Err(PanelError::TooDeep(limits.max_depth));
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct ContentBudget {
    bytes: usize,
    field_ids: HashSet<String>,
}

impl ContentBudget {
    fn check(&mut self, node: &Node, index: usize, limits: &PanelLimits) -> Result<(), PanelError> {
        let mut add = |s: &str| {
            self.bytes = self.bytes.saturating_add(s.len());
            if s.len() > limits.max_string_bytes || self.bytes > limits.max_text_bytes {
                Err(PanelError::TextTooLong)
            } else {
                Ok(())
            }
        };
        let bad_id = |id: &str| PanelError::BadId {
            node: index,
            id: id.chars().take(80).collect(),
        };
        match node {
            Node::Text { text } | Node::Heading { text } => add(text)?,
            Node::Button {
                action,
                label,
                payload,
            } => {
                if !is_valid_id(action) {
                    return Err(bad_id(action));
                }
                add(action)?;
                add(label)?;
                add(payload)?;
            }
            Node::Field(f) => {
                if !is_valid_id(&f.id) || !self.field_ids.insert(f.id.clone()) {
                    return Err(bad_id(&f.id));
                }
                add(&f.id)?;
                add(&f.label)?;
                add(&f.value)?;
                if let Some(p) = &f.placeholder {
                    add(p)?;
                }
            }
            Node::List { .. } | Node::Row { .. } | Node::Divider => {}
        }
        Ok(())
    }
}

impl PanelTree {
    /// Rechecks a nested tree received by the window, including its advertised size.
    ///
    /// # Errors
    /// Returns the first structural or content limit that the tree violates.
    pub fn validate(&self, limits: &PanelLimits) -> Result<(), PanelError> {
        let mut content = ContentBudget::default();
        let mut stack = vec![(&self.root, 1)];
        let mut count = 0usize;
        while let Some((node, depth)) = stack.pop() {
            count += 1;
            if count > limits.max_nodes {
                return Err(PanelError::TooManyNodes {
                    count,
                    max: limits.max_nodes,
                });
            }
            if depth > limits.max_depth {
                return Err(PanelError::TooDeep(limits.max_depth));
            }
            content.check(node, count - 1, limits)?;
            if let Node::Row { children } | Node::List { children } = node {
                if children.len() > limits.max_children {
                    return Err(PanelError::TooManyChildren(count - 1));
                }
                stack.extend(children.iter().rev().map(|child| (child, depth + 1)));
            }
        }
        if count != self.node_count {
            return Err(PanelError::Structure {
                node: 0,
                reason: "node count mismatch",
            });
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> RawNode {
        RawNode::leaf(RawNodeKind::Text { text: t.into() })
    }

    fn list(children: &[u32]) -> RawNode {
        RawNode {
            kind: RawNodeKind::List,
            children: children.to_vec(),
        }
    }

    fn button(action: &str) -> RawNode {
        RawNode::leaf(RawNodeKind::Button {
            action: action.into(),
            label: "Go".into(),
            payload: "{}".into(),
        })
    }

    fn field(id: &str) -> RawNode {
        RawNode::leaf(RawNodeKind::Field(FieldNode {
            id: id.into(),
            label: "Name".into(),
            value: String::new(),
            placeholder: Some("type here".into()),
        }))
    }

    fn panel(nodes: Vec<RawNode>) -> Result<PanelTree, PanelError> {
        PanelTree::from_raw(RawPanel { nodes }, &PanelLimits::PANEL)
    }

    /// A chain list -> list -> ... -> text, `depth` nodes long.
    fn chain(depth: usize) -> RawPanel {
        let mut nodes: Vec<RawNode> = (1..depth).map(|i| list(&[i as u32])).collect();
        nodes.push(text("leaf"));
        RawPanel { nodes }
    }

    #[test]
    fn nested_snapshots_check_the_actual_tree_against_the_destination_limits() {
        let tree = PanelTree::from_raw(chain(9), &PanelLimits::PANEL).unwrap();
        assert_eq!(tree.validate(&PanelLimits::PANEL), Ok(()));
        assert_eq!(
            tree.validate(&PanelLimits::TOOL_CARD),
            Err(PanelError::TooDeep(8))
        );

        let mut tree = panel(vec![list(&[1, 2]), field("name"), field("other")]).unwrap();
        tree.node_count = 1;
        assert!(matches!(
            tree.validate(&PanelLimits::PANEL),
            Err(PanelError::Structure { .. })
        ));
        tree.node_count = 3;
        if let Node::List { children } = &mut tree.root {
            children[1] = children[0].clone();
        }
        assert!(matches!(
            tree.validate(&PanelLimits::PANEL),
            Err(PanelError::BadId { .. })
        ));

        let tree = panel(vec![text(&"x".repeat(8193))]).unwrap();
        assert_eq!(
            tree.validate(&PanelLimits::TOOL_CARD),
            Err(PanelError::TextTooLong)
        );
    }
    #[test]
    fn a_tree_is_built_in_order() {
        let tree = panel(vec![
            list(&[1, 2, 5]),
            RawNode::leaf(RawNodeKind::Heading {
                text: "Stats".into(),
            }),
            RawNode {
                kind: RawNodeKind::Row,
                children: vec![3, 4],
            },
            field("name"),
            button("save"),
            RawNode::leaf(RawNodeKind::Divider),
        ])
        .unwrap();
        assert_eq!(tree.node_count, 6);
        let Node::List { children } = &tree.root else {
            panic!("root is not a list")
        };
        assert_eq!(children.len(), 3);
        assert!(matches!(&children[0], Node::Heading { text } if text == "Stats"));
        let Node::Row { children: row } = &children[1] else {
            panic!("no row")
        };
        assert!(matches!(&row[0], Node::Field(f) if f.id == "name"));
        assert!(matches!(&row[1], Node::Button { action, .. } if action == "save"));
        assert_eq!(children[2], Node::Divider);
        // The checked tree goes to the window as JSON.
        let json = serde_json::to_string(&tree).unwrap();
        assert_eq!(serde_json::from_str::<PanelTree>(&json).unwrap(), tree);
    }

    #[test]
    fn a_raw_panel_reads_from_json() {
        let raw: RawPanel = serde_json::from_str(
            r#"{"nodes":[{"kind":"list","children":[1]},{"kind":"text","text":"hi"}]}"#,
        )
        .unwrap();
        let tree = PanelTree::from_raw(raw, &PanelLimits::PANEL).unwrap();
        assert_eq!(tree.node_count, 2);
    }

    #[test]
    fn a_tree_past_the_limits_is_refused() {
        let limits = PanelLimits::PANEL;
        // Too many nodes.
        let mut nodes = vec![list(&(1..=limits.max_nodes as u32).collect::<Vec<_>>())];
        nodes.extend((0..limits.max_nodes).map(|_| text("x")));
        assert!(matches!(panel(nodes), Err(PanelError::TooManyNodes { .. })));
        // Too deep, by one.
        assert!(PanelTree::from_raw(chain(limits.max_depth), &limits).is_ok());
        assert_eq!(
            PanelTree::from_raw(chain(limits.max_depth + 1), &limits),
            Err(PanelError::TooDeep(limits.max_depth))
        );
        // Too many children of one node.
        let wide: Vec<u32> = (1..=limits.max_children as u32 + 1).collect();
        let mut nodes = vec![list(&wide)];
        nodes.extend(wide.iter().map(|_| RawNode::leaf(RawNodeKind::Divider)));
        assert_eq!(panel(nodes), Err(PanelError::TooManyChildren(0)));
        // One string too long.
        let long = "x".repeat(limits.max_string_bytes + 1);
        assert_eq!(panel(vec![text(&long)]), Err(PanelError::TextTooLong));
        // All strings together too long.
        let chunk = "x".repeat(limits.max_string_bytes);
        let n = limits.max_text_bytes / limits.max_string_bytes + 1;
        let mut nodes = vec![list(&(1..=n as u32).collect::<Vec<_>>())];
        nodes.extend((0..n).map(|_| text(&chunk)));
        assert_eq!(panel(nodes), Err(PanelError::TextTooLong));
        // A tool card has tighter limits than a panel.
        assert!(PanelTree::from_raw(chain(9), &PanelLimits::TOOL_CARD).is_err());
        assert!(PanelTree::from_raw(RawPanel::default(), &limits).is_err());
    }

    #[test]
    fn broken_structure_is_refused() {
        let structure =
            |r: Result<PanelTree, PanelError>| matches!(r, Err(PanelError::Structure { .. }));
        // A cycle back to the root.
        assert!(structure(panel(vec![list(&[1]), list(&[0])])));
        // A child pointing to itself.
        assert!(structure(panel(vec![list(&[0])])));
        // Out of range.
        assert!(structure(panel(vec![list(&[5])])));
        // Two parents.
        assert!(structure(panel(vec![list(&[1, 2]), list(&[2]), text("x")])));
        // The same child twice.
        assert!(structure(panel(vec![list(&[1, 1]), text("x")])));
        // An orphan.
        assert!(structure(panel(vec![list(&[]), text("x")])));
        // Children on a leaf.
        let mut leaf = text("x");
        leaf.children = vec![1];
        assert!(structure(panel(vec![leaf, text("y")])));
    }

    #[test]
    fn ids_are_checked() {
        assert!(matches!(
            panel(vec![button("../x")]),
            Err(PanelError::BadId { .. })
        ));
        assert!(matches!(
            panel(vec![list(&[1, 2]), field("name"), field("name")]),
            Err(PanelError::BadId { .. })
        ));
        assert!(panel(vec![list(&[1, 2]), button("save"), button("save")]).is_ok());
    }
}
