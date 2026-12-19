//! Fixed export operations. Validate a passive vector document again in native code
//! before giving bytes to the owner or allocating a transparent raster.
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use browser_proto::artifact_policy::Events;
use resvg::{tiny_skia, usvg};
use serde_json::{Value, json};
use usvg::roxmltree::{Document, ParsingOptions};
use webview2_com::ExecuteScriptCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use windows::core::HSTRING;

const MAX_SVG: usize = 512 * 1024;
const MAX_PIXELS: u32 = 1_048_576;
const MAX_PNG: usize = MAX_PIXELS as usize * 4 + 65_536;
const NS: &str = "http://www.w3.org/2000/svg";

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Format {
    Svg,
    Png,
}

struct Flight(Arc<AtomicBool>);
impl Drop for Flight {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) fn start(
    view: Option<&ICoreWebView2>,
    events: &Events,
    format: Format,
    reply: impl Fn(Value) + Send + Sync + 'static,
) -> Result<()> {
    let view = view.context("artifact tab closed")?;
    let url = events
        .mermaid_url
        .as_deref()
        .context("export requires a Mermaid artifact")?;
    ensure!(
        browser_proto::artifact_policy::url(view)? == url
            && events.documents.get() == 1
            && events.assets.get() >= 3,
        "Mermaid document is not ready"
    );
    ensure!(
        !events.exporting.swap(true, Ordering::AcqRel),
        "diagram export in progress"
    );
    let flight = Flight(events.exporting.clone());
    let done = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
        let reply = Arc::new(reply);
        let on_error = reply.clone();
        let result = status.map_err(anyhow::Error::from).and_then(|()| {
            // ExecuteScript returns JSON. Quotes and escapes can expand the wire representation.
            ensure!(
                value.len() <= MAX_SVG * 6 + 1024,
                "oversized WebView2 snapshot"
            );
            std::thread::Builder::new()
                .name("artifact-export".into())
                .spawn(move || {
                    let _flight = flight;
                    match export(&value, format) {
                        Ok(result) => reply(result),
                        Err(error) => reply(json!({"ok":false,"error":error.to_string()})),
                    }
                })?;
            Ok(())
        });
        if let Err(error) = result {
            on_error(json!({"ok":false,"error":error.to_string()}));
        }
        Ok(())
    }));
    // SAFETY: fixed source evaluated only in the controller's current top-level document.
    unsafe {
        view.ExecuteScript(&HSTRING::from(include_str!("diagram_snapshot.js")), &done)?;
    }
    Ok(())
}

fn export(value: &str, format: Format) -> Result<Value> {
    let snapshot: Value = serde_json::from_str(value)?;
    if let Some(error) = snapshot["error"].as_str() {
        bail!("{}", error.chars().take(160).collect::<String>());
    }
    let width = u32::try_from(
        snapshot["width"]
            .as_u64()
            .context("missing diagram width")?,
    )?;
    let height = u32::try_from(
        snapshot["height"]
            .as_u64()
            .context("missing diagram height")?,
    )?;
    ensure!(
        (1..=2048).contains(&width) && (1..=2048).contains(&height) && width * height <= MAX_PIXELS,
        "diagram exceeds export dimensions"
    );
    let svg = snapshot["svg"]
        .as_str()
        .context("missing rendered diagram")?;
    let xml = validate(svg, width, height)?;
    let (mime, bytes) = match format {
        Format::Svg => ("image/svg+xml", svg.as_bytes().to_vec()),
        Format::Png => ("image/png", raster(&xml, width, height)?),
    };
    Ok(json!({"ok":true,"mime":mime,"width":width,"height":height,
        "base64":base64::engine::general_purpose::STANDARD.encode(bytes)}))
}

fn validate(svg: &str, width: u32, height: u32) -> Result<Document<'_>> {
    ensure!(
        svg.len() <= MAX_SVG && !svg.contains("<!") && !svg.contains("<?"),
        "invalid static SVG"
    );
    let doc = Document::parse_with_options(
        svg,
        ParsingOptions {
            nodes_limit: 4097,
            ..Default::default()
        },
    )?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name((NS, "svg"))
            && root.attribute("width") == Some(width.to_string().as_str())
            && root.attribute("height") == Some(height.to_string().as_str()),
        "wrong SVG dimensions"
    );
    let bounds: Vec<f64> = root
        .attribute("viewBox")
        .context("missing viewBox")?
        .split_ascii_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()?;
    ensure!(
        bounds.len() == 4
            && bounds.iter().all(|v| v.is_finite())
            && bounds[2].ceil() == f64::from(width)
            && bounds[3].ceil() == f64::from(height),
        "wrong diagram viewBox"
    );
    let mut ids = HashMap::new();
    let mut references = HashSet::new();
    let mut shadows = 0;
    for node in root.descendants().filter(|n| n.is_element()) {
        let tag = node.tag_name();
        ensure!(
            tag.namespace() == Some(NS)
                && node.ancestors().count() <= 50
                && matches!(
                    tag.name(),
                    "svg"
                        | "g"
                        | "defs"
                        | "marker"
                        | "path"
                        | "rect"
                        | "circle"
                        | "ellipse"
                        | "line"
                        | "polyline"
                        | "polygon"
                        | "text"
                        | "tspan"
                        | "title"
                        | "desc"
                        | "linearGradient"
                        | "radialGradient"
                        | "stop"
                )
                && (tag.name() != "svg" || node == root),
            "unsupported static SVG element"
        );
        ensure!(node.attributes().len() <= 64, "too many SVG attributes");
        if let Some(id) = node.attribute("id") {
            ensure!(ids.insert(id, tag.name()).is_none(), "duplicate SVG id");
        }
        if tag.name() == "marker" {
            ensure!(
                node.descendants().take(33).count() <= 32,
                "oversized marker"
            );
        }
        for attr in node.attributes() {
            let (key, value) = (attr.name(), attr.value());
            ensure!(
                attr.namespace().is_none() && value.len() <= 32768,
                "unsupported SVG attribute"
            );
            if key == "filter" {
                shadows += 1;
                let color = value
                    .strip_prefix("drop-shadow(#")
                    .and_then(|s| s.strip_suffix(" 1px 2px 2px)"));
                ensure!(
                    tag.name() == "rect"
                        && shadows <= 128
                        && color.is_some_and(
                            |s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit())
                        ),
                    "unsupported SVG filter"
                );
                continue;
            }
            if let Some(id) = value
                .strip_prefix("url(#")
                .and_then(|v| v.strip_suffix(')'))
            {
                ensure!(
                    matches!(key, "marker-start" | "marker-end" | "fill" | "stroke")
                        && identifier(id)
                        && !node.ancestors().any(|a| matches!(
                            a.tag_name().name(),
                            "marker" | "linearGradient" | "radialGradient"
                        )),
                    "unsupported SVG reference"
                );
                references.insert((key, id));
            } else {
                ensure!(
                    passive_attribute(key, value),
                    "unsupported static SVG attribute: {key}"
                );
            }
        }
    }
    for (key, id) in references {
        let target = ids.get(id).copied();
        let valid = if key.starts_with("marker-") {
            target == Some("marker")
        } else {
            matches!(target, Some("linearGradient" | "radialGradient"))
        };
        ensure!(valid, "unknown or unsuitable SVG fragment");
    }
    Ok(doc)
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

fn passive_attribute(key: &str, value: &str) -> bool {
    let scalar =
        |b: u8| b.is_ascii_alphanumeric() || b.is_ascii_whitespace() || b"+-.,%".contains(&b);
    match key {
        "id" => identifier(value),
        "class" => value.split_ascii_whitespace().all(identifier),
        "marker-start" | "marker-end" => value == "none",
        "font-family" => value
            .chars()
            .all(|c| c.is_alphanumeric() || " ,_-'\"".contains(c)),
        "color" | "fill" | "stroke" | "stop-color" => {
            if matches!(value, "context-fill" | "context-stroke") {
                return true;
            }
            if value.bytes().all(|b| b.is_ascii_alphabetic()) {
                return !value.is_empty();
            }
            if let Some(hex) = value.strip_prefix('#') {
                return matches!(hex.len(), 3 | 4 | 6 | 8)
                    && hex.bytes().all(|b| b.is_ascii_hexdigit());
            }
            value
                .strip_prefix("rgb(")
                .or_else(|| value.strip_prefix("rgba("))
                .and_then(|v| v.strip_suffix(')'))
                .is_some_and(|v| {
                    v.bytes()
                        .all(|b| b.is_ascii_digit() || b" ,.%+-/".contains(&b))
                })
        }
        "transform" | "gradientTransform" => {
            let mut transforms = value.trim();
            while !transforms.is_empty() {
                let Some((name, rest)) = transforms.split_once('(') else {
                    return false;
                };
                let Some((coords, next)) = rest.split_once(')') else {
                    return false;
                };
                if !matches!(
                    name.trim(),
                    "matrix" | "rotate" | "translate" | "scale" | "skewX" | "skewY"
                ) || !coords
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b" ,.+-eE".contains(&b))
                {
                    return false;
                }
                transforms = next.trim_start_matches([' ', ',']);
            }
            true
        }
        "x"
        | "y"
        | "x1"
        | "x2"
        | "y1"
        | "y2"
        | "cx"
        | "cy"
        | "r"
        | "rx"
        | "ry"
        | "dx"
        | "dy"
        | "d"
        | "points"
        | "width"
        | "height"
        | "viewBox"
        | "preserveAspectRatio"
        | "refX"
        | "refY"
        | "markerWidth"
        | "markerHeight"
        | "markerUnits"
        | "orient"
        | "offset"
        | "gradientUnits"
        | "fx"
        | "fy"
        | "textLength"
        | "lengthAdjust"
        | "display"
        | "visibility"
        | "opacity"
        | "fill-rule"
        | "fill-opacity"
        | "stroke-width"
        | "stroke-opacity"
        | "stroke-linecap"
        | "stroke-linejoin"
        | "stroke-miterlimit"
        | "stroke-dasharray"
        | "stroke-dashoffset"
        | "font-size"
        | "font-style"
        | "font-weight"
        | "text-anchor"
        | "dominant-baseline"
        | "alignment-baseline"
        | "letter-spacing"
        | "stop-opacity" => value.bytes().all(scalar),
        _ => false,
    }
}

fn raster(doc: &Document<'_>, width: u32, height: u32) -> Result<Vec<u8>> {
    let mut options = usvg::Options {
        font_family: "Arial".into(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    if doc.descendants().any(|n| n.has_tag_name((NS, "text"))) {
        let fonts = PathBuf::from(std::env::var_os("SystemRoot").context("missing Windows fonts")?)
            .join("Fonts");
        ensure!(
            fonts.is_absolute()
                && matches!(fonts.components().next(),
            Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))),
            "local Windows font directory required"
        );
        let db = options.fontdb_mut();
        for name in [
            "arial.ttf",
            "arialbd.ttf",
            "ariali.ttf",
            "arialbi.ttf",
            "trebuc.ttf",
            "trebucbd.ttf",
            "trebucit.ttf",
            "trebucbi.ttf",
            "verdana.ttf",
            "verdanab.ttf",
            "segoeui.ttf",
            "segoeuib.ttf",
        ] {
            let file = fonts.join(name);
            if std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= 4 * 1024 * 1024) {
                let _ = db.load_font_file(file);
            }
        }
        ensure!(
            db.faces().next().is_some(),
            "no local diagram font available"
        );
        db.set_sans_serif_family("Arial");
    }
    let tree = usvg::Tree::from_xmltree(doc, &options)?;
    let mut pixmap =
        tiny_skia::Pixmap::new(width, height).context("cannot allocate diagram pixels")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    let bytes = pixmap.encode_png()?;
    ensure!(bytes.len() <= MAX_PNG, "encoded PNG exceeds export limit");
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svg(body: &str) -> String {
        format!(r#"<svg xmlns="{NS}" width="16" height="12" viewBox="0 0 16 12">{body}</svg>"#)
    }

    #[test]
    fn passive_svg_bytes_survive_the_reply_and_raster_has_an_alpha_margin() {
        let source = svg(r##"<rect x="2" y="2" width="8" height="6" fill="#00ff00"/>"##);
        let payload = json!({"svg":source,"width":16,"height":12}).to_string();
        let vector = export(&payload, Format::Svg).unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(vector["base64"].as_str().unwrap())
                .unwrap(),
            source.as_bytes()
        );
        let raster = export(&payload, Format::Png).unwrap();
        let encoded = base64::engine::general_purpose::STANDARD
            .decode(raster["base64"].as_str().unwrap())
            .unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(encoded))
            .read_info()
            .unwrap();
        let mut rgba = vec![0; 16 * 12 * 4];
        let info = reader.next_frame(&mut rgba).unwrap();
        assert_eq!(
            (info.width, info.height, info.color_type),
            (16, 12, png::ColorType::Rgba)
        );
        assert_eq!(&rgba[..4], &[0, 0, 0, 0]);
        assert_eq!(&rgba[(3 * 16 + 3) * 4..(3 * 16 + 4) * 4], &[0, 255, 0, 255]);
    }

    #[test]
    fn only_resolved_local_paint_and_passive_geometry_are_exportable() {
        for content in [
            r#"<image href="picture.png"/>"#,
            r#"<g style="fill:red"/>"#,
            r#"<path fill="url(palette.svg)"/>"#,
            r#"<path marker-end="url(#absent)"/>"#,
            r#"<foreignObject/>"#,
            r#"<g xmlns="urn:other"/>"#,
            r#"<style/>"#,
            r##"<rect filter="url(#example)"/>"##,
            r##"<rect filter="drop-shadow(#b9b9b9 1px 2px 2000px)"/>"##,
        ] {
            assert!(validate(&svg(content), 16, 12).is_err(), "{content}");
        }
        let local = svg(
            r#"<defs><marker id="end"><path d="M0 0L3 1"/></marker></defs><path marker-end="url(#end)" d="M0 0L10 4"/>"#,
        );
        assert!(validate(&local, 16, 12).is_ok());
        assert!(validate(&local, 17, 12).is_err());
        let shadow =
            svg(r##"<rect width="4" height="4" filter="drop-shadow(#b9b9b9 1px 2px 2px)"/>"##);
        assert!(validate(&shadow, 16, 12).is_ok());
    }
}
