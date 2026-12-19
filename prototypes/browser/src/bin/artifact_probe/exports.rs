use std::io::Cursor;

use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use browser_proto::Helper;
use resvg::usvg::roxmltree::{Document, Node, ParsingOptions};
use serde_json::{Value, json};

fn bytes(
    helper: &mut Helper,
    verb: &str,
    mime: &str,
    width: u32,
    height: u32,
    limit: usize,
) -> Result<Vec<u8>> {
    let reply = helper.call(verb, "", super::TIMEOUT)?;
    ensure!(reply["ok"] == true, "{verb}: {}", reply["error"]);
    ensure!(
        reply["width"] == width && reply["height"] == height && reply["mime"] == mime,
        "wrong export metadata"
    );
    let encoded = reply["base64"].as_str().context("missing export bytes")?;
    ensure!(encoded.len() <= limit.div_ceil(3) * 4, "oversized response");
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    ensure!(!bytes.is_empty() && bytes.len() <= limit, "invalid size");
    Ok(bytes)
}

fn class(node: Node<'_, '_>, name: &str) -> bool {
    node.attribute("class")
        .is_some_and(|classes| classes.split_ascii_whitespace().any(|c| c == name))
}

pub(super) fn verify(helper: &mut Helper, state: &Value, fixture: bool) -> Result<Value> {
    let width = state["width"]
        .as_f64()
        .context("missing viewBox width")?
        .ceil() as u32;
    let height = state["height"]
        .as_f64()
        .context("missing viewBox height")?
        .ceil() as u32;
    ensure!(
        (1..=2048).contains(&width) && (1..=2048).contains(&height) && width * height <= 1_048_576,
        "diagram outside export limits"
    );
    ensure!(
        helper.call("artifact-export-svg", "unexpected", super::TIMEOUT)?["ok"] == false,
        "export accepted an argument"
    );
    let svg = bytes(
        helper,
        "artifact-export-svg",
        "image/svg+xml",
        width,
        height,
        524288,
    )?;
    let markup = std::str::from_utf8(&svg)?;
    let xml = Document::parse_with_options(
        markup,
        ParsingOptions {
            nodes_limit: 4097,
            ..Default::default()
        },
    )?;
    let root = xml.root_element();
    ensure!(
        root.has_tag_name(("http://www.w3.org/2000/svg", "svg"))
            && root.attribute("width").and_then(|v| v.parse::<u32>().ok()) == Some(width)
            && root.attribute("height").and_then(|v| v.parse::<u32>().ok()) == Some(height),
        "invalid SVG root"
    );
    for node in root.descendants().filter(Node::is_element) {
        ensure!(
            !matches!(
                node.tag_name().name(),
                "style" | "script" | "image" | "foreignObject" | "a" | "use"
            ),
            "unexpected SVG content"
        );
        for a in node.attributes() {
            ensure!(
                a.namespace().is_none()
                    && !a.name().starts_with("on")
                    && !matches!(a.name(), "href" | "style"),
                "active attribute in SVG"
            );
            if a.value().contains("url(") {
                let id = a
                    .value()
                    .strip_prefix("url(#")
                    .and_then(|v| v.strip_suffix(')'))
                    .context("nonlocal SVG URL")?;
                ensure!(
                    root.descendants().any(|n| n.attribute("id") == Some(id)),
                    "unresolved local SVG reference"
                );
            }
        }
    }
    if fixture {
        let nodes: Vec<_> = root
            .descendants()
            .filter(|n| n.has_tag_name("g") && class(*n, "node"))
            .collect();
        let edges: Vec<_> = root
            .descendants()
            .filter(|n| n.has_tag_name("path") && class(*n, "flowchart-link"))
            .collect();
        ensure!(
            nodes.len() == 2 && edges.len() == 1,
            "missing SVG nodes or edge"
        );
        for label in ["Start", "Finish"] {
            ensure!(
                nodes.iter().any(|n| n
                    .descendants()
                    .any(|v| v.is_text() && v.text() == Some(label))
                    && n.descendants()
                        .any(|v| matches!(v.tag_name().name(), "rect" | "polygon" | "path"))),
                "missing shape or label {label}"
            );
        }
        ensure!(
            edges[0].attribute("d").is_some_and(|v| v.len() > 4)
                && edges[0]
                    .attribute("marker-end")
                    .is_some_and(|v| v.starts_with("url(#")),
            "missing directed edge"
        );
    }

    let png = bytes(
        helper,
        "artifact-export-png",
        "image/png",
        width,
        height,
        4 * 1_048_576 + 65_536,
    )?;
    let mut reader = png::Decoder::new(Cursor::new(&png)).read_info()?;
    let info = reader.info();
    ensure!(
        info.width == width
            && info.height == height
            && info.color_type == png::ColorType::Rgba
            && info.bit_depth == png::BitDepth::Eight,
        "wrong PNG dimensions or channels"
    );
    let size = (width * height * 4) as usize;
    ensure!(
        reader.output_buffer_size() == Some(size),
        "wrong PNG buffer size"
    );
    let mut pixels = vec![0; size];
    let frame = reader.next_frame(&mut pixels)?;
    ensure!(
        frame.buffer_size() == size && frame.width == width && frame.height == height,
        "incomplete PNG"
    );
    let (rgba, _) = pixels.as_chunks::<4>();
    let transparent = rgba.iter().filter(|p| p[3] == 0).count();
    let painted = size / 4 - transparent;
    ensure!(painted > 0, "empty PNG");
    if fixture {
        ensure!(
            transparent > 0 && painted > 100 && pixels[..4] == [0, 0, 0, 0],
            "missing transparent margin or diagram"
        );
        let mut opaque = rgba.iter().filter(|p| p[3] == 255);
        let first = opaque.next().context("PNG has no opaque pixels")?;
        ensure!(
            opaque.any(|p| p[..3] != first[..3]),
            "PNG has no contrasting ink and fill"
        );
    }
    Ok(
        json!({"width":width,"height":height,"svg_bytes":svg.len(),"png_bytes":png.len(),
        "painted_pixels":painted,"transparent_pixels":transparent}),
    )
}
