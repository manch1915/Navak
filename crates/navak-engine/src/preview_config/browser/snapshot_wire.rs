//! Only top-document accessibility labels and layout presence cross the private pipe.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) const MAX_FRAME: usize = 1024 * 1024;
pub(crate) const MAX_CDP: usize = 4 * 1024 * 1024;
const MAX_NODES: usize = 8192;
const FLAGS: [&str; 7] = [
    "checked", "disabled", "expanded", "focused", "selected", "required", "pressed",
];

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tree {
    nodes: Vec<Node>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Node {
    id: String,
    parent: Option<String>,
    children: Vec<String>,
    backend: Option<i64>,
    bounds: Option<[u64; 4]>,
    ignored: bool,
    role: String,
    name: String,
    flags: u8,
}

fn id(raw: &Value) -> Option<&str> {
    let id = raw.as_str()?;
    (!id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_:".contains(&c)))
    .then_some(id)
}

// Chromium may expose a field's current value as visible StaticText or as a
// separate accessibility node owned by another element. Check its DOM ancestry
// independently of the accessibility tree before retaining any name.
fn field_nodes(doc: &Value, strings: &[Value], ids: &[Value]) -> Option<HashSet<i64>> {
    let names = doc.pointer("/nodes/nodeName")?.as_array()?;
    let parents = doc.pointer("/nodes/parentIndex")?.as_array()?;
    let attributes = doc.pointer("/nodes/attributes")?.as_array()?;
    if [names.len(), parents.len(), attributes.len()]
        .iter()
        .any(|n| *n != ids.len())
    {
        return None;
    }
    let string = |index: &Value| {
        strings
            .get(usize::try_from(index.as_u64()?).ok()?)?
            .as_str()
    };
    let mut within = Vec::with_capacity(ids.len());
    let mut excluded = HashSet::new();
    for (index, backend) in ids.iter().enumerate() {
        let parent = parents[index].as_i64()?;
        let inherited = if index == 0 && parent == -1 {
            false
        } else {
            *within.get(usize::try_from(parent).ok()?)?
        };
        let tag = string(&names[index])?;
        let attrs = attributes[index].as_array()?;
        let (pairs, remainder) = attrs.as_chunks::<2>();
        if !remainder.is_empty() {
            return None;
        }
        let mut editable = false;
        for [name, _] in pairs {
            if string(name)?.eq_ignore_ascii_case("contenteditable") {
                editable = true;
            }
        }
        let field = inherited
            || editable
            || ["input", "textarea", "select", "option", "datalist"]
                .iter()
                .any(|name| tag.eq_ignore_ascii_case(name));
        within.push(field);
        if field {
            excluded.insert(backend.as_i64()?);
        }
    }
    Some(excluded)
}

impl Tree {
    pub(crate) fn valid(&self) -> bool {
        let Some(root) = self.nodes.first() else {
            return false;
        };
        if self.nodes.len() > MAX_NODES || root.parent.is_some() || root.role != "RootWebArea" {
            return false;
        }
        let mut seen = HashSet::new();
        let label = |s: &str| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
        };
        self.nodes.iter().all(|n| {
            let rect_ok = n.bounds.is_some_and(|bits| {
                let [x, y, w, h] = bits.map(f64::from_bits);
                [x, y, w, h].iter().all(|v| v.is_finite())
                    && w > 0.0
                    && h > 0.0
                    && x + w > 0.0
                    && y + h > 0.0
            });
            label(&n.id)
                && seen.insert(&n.id)
                && n.parent.as_deref().is_none_or(label)
                && n.children.iter().all(|c| label(c))
                && n.role.len() <= 48
                && n.role.bytes().all(|c| c.is_ascii_alphanumeric())
                && n.name.len() <= 16_384
                && (!n.ignored || n.name.is_empty())
                && (n.ignored || (n.backend.is_some_and(|id| id > 0) && rect_ok))
        }) && self.nodes.iter().all(|n| {
            n.children.iter().all(|c| seen.contains(c))
                && n.parent.as_ref().is_none_or(|p| seen.contains(p))
        })
    }
    pub(crate) fn mask_names(&mut self, mask: impl Fn(&str) -> String) {
        for node in &mut self.nodes {
            node.name = mask(&node.name);
        }
    }
    /// Reject incomplete visibility and nested documents. Form values, attributes,
    /// URLs, descriptions and arbitrary AX properties never enter this representation.
    pub(crate) fn document(layout: &Value) -> Option<(&Value, &str, &str)> {
        let [doc] = layout.get("documents")?.as_array()?.as_slice() else {
            return None;
        };
        // Out-of-process frame nodes need not appear as another DOMSnapshot
        // document. Compare Chromium's frame identities before joining backend IDs.
        let frame_index = usize::try_from(doc.get("frameId")?.as_u64()?).ok()?;
        let frame = layout
            .get("strings")?
            .as_array()?
            .get(frame_index)?
            .as_str()?;
        if frame.is_empty()
            || frame.len() > 128
            || !frame
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_:".contains(&c))
        {
            return None;
        }
        let location = usize::try_from(doc.get("documentURL")?.as_u64()?).ok()?;
        let url = layout.get("strings")?.as_array()?.get(location)?.as_str()?;
        if url.is_empty() || url.len() > 16_384 {
            return None;
        }
        Some((doc, frame, url))
    }
    pub(crate) fn from_native(ax: &Value, layout: &Value) -> Option<Self> {
        let (doc, frame, _) = Self::document(layout)?;
        let backend = doc.pointer("/nodes/backendNodeId")?.as_array()?;
        let indexes = doc.pointer("/layout/nodeIndex")?.as_array()?;
        let boxes = doc.pointer("/layout/bounds")?.as_array()?;
        if backend.is_empty()
            || backend.len() > MAX_NODES * 4
            || indexes.len() != boxes.len()
            || indexes.len() > MAX_NODES * 4
        {
            return None;
        }
        let fields = field_nodes(doc, layout.get("strings")?.as_array()?, backend)?;
        let mut visible = HashMap::new();
        for (index, rect) in indexes.iter().zip(boxes) {
            let node = backend
                .get(usize::try_from(index.as_u64()?).ok()?)?
                .as_i64()?;
            let [x, y, w, h] = rect.as_array()?.as_slice() else {
                return None;
            };
            let (x, y, w, h) = (x.as_f64()?, y.as_f64()?, w.as_f64()?, h.as_f64()?);
            if w > 0.0 && h > 0.0 && x + w > 0.0 && y + h > 0.0 {
                visible.insert(node, [x, y, w, h].map(f64::to_bits));
            }
        }
        let rows = ax.get("nodes")?.as_array()?;
        if rows.is_empty() || rows.len() > MAX_NODES {
            return None;
        }
        let mut ids = HashMap::new();
        let mut field_rows = HashSet::new();
        let mut field_text = HashSet::new();
        for row in rows {
            if row
                .get("frameId")
                .is_some_and(|own| own.as_str() != Some(frame))
            {
                return None;
            }
            let key = id(row.get("nodeId")?)?;
            if ids.insert(key, row).is_some() {
                return None;
            }
            let field = row
                .get("backendDOMNodeId")
                .and_then(Value::as_i64)
                .is_some_and(|n| fields.contains(&n))
                || matches!(
                    row.pointer("/role/value").and_then(Value::as_str),
                    Some(
                        "textbox" | "searchbox" | "combobox" | "listbox" | "spinbutton" | "slider"
                    )
                )
                || row
                    .get("properties")
                    .and_then(Value::as_array)
                    .is_some_and(|props| {
                        props
                            .iter()
                            .any(|p| p.get("name").and_then(Value::as_str) == Some("editable"))
                    });
            if field {
                field_rows.insert(key);
                // A label on an unrelated control can incorporate text from
                // an embedded field, e.g. through aria-labelledby.
                for pointer in ["/name/value", "/value/value"] {
                    if pointer == "/name/value"
                        && !matches!(
                            row.pointer("/role/value").and_then(Value::as_str),
                            Some("StaticText" | "InlineTextBox")
                        )
                    {
                        continue;
                    }
                    if let Some(text) = row
                        .pointer(pointer)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        field_text.insert(text);
                        if field_text.len() > 256 {
                            return None;
                        }
                    }
                }
            }
        }
        let mut roots = rows
            .iter()
            .filter(|r| r.get("parentId").is_none_or(Value::is_null));
        let root = roots.next()?;
        if root.get("frameId").and_then(Value::as_str) != Some(frame) {
            return None;
        }
        if roots.next().is_some() || root.pointer("/role/value")?.as_str()? != "RootWebArea" {
            return None;
        }
        let mut pending = vec![root];
        let mut visited = HashSet::new();
        let mut nodes = Vec::new();
        while let Some(row) = pending.pop() {
            let key = id(row.get("nodeId")?)?;
            if !visited.insert(key) {
                return None;
            }
            let role = row
                .pointer("/role/value")
                .and_then(Value::as_str)
                .unwrap_or("generic");
            let role = if role.len() <= 48 && role.bytes().all(|b| b.is_ascii_alphanumeric()) {
                role
            } else {
                "generic"
            };
            let backend = row.get("backendDOMNodeId").and_then(Value::as_i64);
            let bounds = backend.and_then(|n| visible.get(&n)).copied();
            let ignored = row.get("ignored")?.as_bool()? || bounds.is_none();
            let field = field_rows.contains(key);
            let mut children = Vec::new();
            if !field && !matches!(role, "Iframe" | "IframePresentational" | "WebArea") {
                for child in row
                    .get("childIds")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let key = id(child)?;
                    pending.push(*ids.get(key)?);
                    children.push(key.to_owned());
                }
            }
            let raw = row
                .pointer("/name/value")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = if ignored
                || field
                || role == "RootWebArea"
                || field_text.iter().any(|s| raw.contains(*s))
            {
                ""
            } else if raw.len() > 16_384 {
                "…"
            } else {
                raw
            };
            let mut flags = 0u8;
            if !ignored {
                for prop in row
                    .get("properties")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let name = prop.get("name").and_then(Value::as_str);
                    if let Some(index) = FLAGS.iter().position(|flag| Some(*flag) == name) {
                        let v = prop.pointer("/value/value");
                        if v.is_some_and(|v| {
                            v.as_bool() == Some(true)
                                || matches!(v.as_str(), Some("true" | "mixed"))
                        }) {
                            flags |= 1 << index;
                        }
                    }
                }
            }
            nodes.push(Node {
                id: key.to_owned(),
                parent: row.get("parentId").and_then(id).map(str::to_owned),
                children,
                backend,
                bounds,
                ignored,
                role: role.to_owned(),
                name: name.to_owned(),
                flags,
            });
        }
        let tree = Self { nodes };
        (serde_json::to_vec(&tree).ok()?.len() < MAX_FRAME - 256).then_some(tree)
    }

    /// BrowserTab renders the retained AX fields through its normal masking and
    /// marker path. Every node without a proven visible box is already ignored.
    pub(crate) fn accessibility(&self) -> Value {
        json!({"nodes":self.nodes.iter().map(|n|{
            let properties=FLAGS.iter().enumerate().filter(|(i,_)|n.flags&(1<<i)!=0)
                .map(|(_,name)|json!({"name":name,"value":{"value":true}})).collect::<Vec<_>>();
            let mut node=json!({"nodeId":n.id,"ignored":n.ignored,"childIds":n.children,"backendDOMNodeId":n.backend,
                "role":{"value":n.role},"name":{"value":n.name},"properties":properties});
            if let Some(parent)=&n.parent {node["parentId"]=json!(parent);}
            node
        }).collect::<Vec<_>>()})
    }
    pub(crate) fn layout(&self) -> Value {
        let mut ids = Vec::new();
        let mut indices = Vec::new();
        let mut bounds = Vec::new();
        for node in &self.nodes {
            if let Some(id) = node.backend {
                if let Some(rect) = node.bounds {
                    indices.push(ids.len());
                    bounds.push(rect.map(f64::from_bits));
                }
                ids.push(id);
            }
        }
        json!({"documents":[{"nodes":{"backendNodeId":ids},"layout":{"nodeIndex":indices,"bounds":bounds}}]})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn examples() -> (Value, Value) {
        let row = |id: &str, backend: i64, role: &str, name: &str, kids: &[&str]| {
            json!({"nodeId":id,"backendDOMNodeId":backend,"ignored":false,"role":{"value":role},"name":{"value":name},"childIds":kids,
                "value":{"value":"never forward a form value"},"properties":[{"name":"arbitrary","value":{"value":"private attribute"}}]})
        };
        let mut root = row("1", 1, "RootWebArea", "unused document title", &["2", "3"]);
        root["frameId"] = json!("local-frame");
        let mut visible = row("2", 2, "button", "shown button", &[]);
        visible["parentId"] = json!("1");
        let mut hidden = row("3", 3, "StaticText", "hidden label", &[]);
        hidden["parentId"] = json!("1");
        let ax = json!({"nodes":[root,visible,hidden]});
        let layout = json!({"strings":["local-frame","unused attribute","http://127.0.0.1:30123/studio","#document","BUTTON","SPAN"],"documents":[{"frameId":0,"documentURL":2,"nodes":{"backendNodeId":[1,2,3],"nodeName":[3,4,5],"parentIndex":[-1,0,0],"attributes":[[],[],[]]},"layout":{"nodeIndex":[0,1],"bounds":[[0,0,240,320],[4,5,40,12]]}}]});
        (ax, layout)
    }
    #[test]
    fn input_values_and_editable_text_do_not_cross_as_accessible_descendants() {
        for tag in ["INPUT", "TEXTAREA", "SELECT", "DIV"] {
            let (mut ax, mut layout) = examples();
            layout["strings"][4] = json!(tag);
            layout["strings"][1] = json!("contenteditable");
            let doc = &mut layout["documents"][0];
            if tag == "DIV" {
                doc["nodes"]["attributes"][1] = json!([1, 1]);
            }
            doc["nodes"]["parentIndex"][2] = json!(1);
            doc["layout"]["nodeIndex"] = json!([0, 1, 2]);
            doc["layout"]["bounds"]
                .as_array_mut()
                .unwrap()
                .push(json!([4, 5, 40, 12]));
            ax["nodes"][1]["name"]["value"] = json!("synthetic control value");
            ax["nodes"][2]["name"]["value"] = json!("synthetic descendant value");
            // The text is owned by the accessibility root, even though the
            // corresponding DOM node belongs to the editable field.
            let tree = Tree::from_native(&ax, &layout).unwrap();
            assert!(tree.valid());
            assert!(!serde_json::to_string(&tree).unwrap().contains("synthetic"));
        }
    }
    #[test]
    fn an_unrelated_controls_accessible_name_cannot_quote_a_field_value() {
        let (mut ax, mut layout) = examples();
        layout["strings"][5] = json!("INPUT");
        ax["nodes"][2]["value"]["value"] = json!("fixture-entered-value");
        ax["nodes"][1]["name"]["value"] = json!("Open fixture-entered-value now");
        let tree = Tree::from_native(&ax, &layout).unwrap();
        assert!(tree.valid());
        assert!(
            !serde_json::to_string(&tree)
                .unwrap()
                .contains("fixture-entered-value")
        );
    }
    #[test]
    fn only_visible_names_and_safe_structure_cross_the_private_channel() {
        let (ax, layout) = examples();
        let tree = Tree::from_native(&ax, &layout).unwrap();
        let wire = serde_json::to_string(&tree).unwrap();
        assert!(wire.contains("shown button"));
        for omitted in [
            "hidden label",
            "unused document title",
            "unused attribute",
            "private attribute",
            "never forward a form value",
        ] {
            assert!(!wire.contains(omitted));
        }
        assert!(
            tree.accessibility()["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|node| node["name"]["value"] == "shown button")
        );
    }
    #[test]
    fn incomplete_layout_foreign_documents_and_duplicate_ids_are_refused() {
        let (ax, layout) = examples();
        let mut nested = layout.clone();
        nested["documents"]
            .as_array_mut()
            .unwrap()
            .push(layout["documents"][0].clone());
        let mut malformed = layout.clone();
        malformed["documents"][0]["layout"]["bounds"] = json!([]);
        assert!(
            Tree::from_native(&ax, &nested).is_none()
                && Tree::from_native(&ax, &malformed).is_none()
        );
        let mut duplicate = ax.clone();
        let mut foreign = ax;
        foreign["nodes"][1]["frameId"] = json!("unrelated-frame");
        assert!(Tree::from_native(&foreign, &layout).is_none());
        duplicate["nodes"][1]["nodeId"] = json!("1");
        assert!(Tree::from_native(&duplicate, &layout).is_none());
    }
}
