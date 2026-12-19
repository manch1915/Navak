//! Page-coordinate regions derived from one complete Chromium layout snapshot.
use super::{
    Check,
    description::{Frames, MAX_TEXT, Observed, Snapshot},
    invalid,
};
use crate::{fields::sensitive_reason, picker::Rect};
use navak_redact::Redactor;
use std::{collections::BTreeSet, ops::Range};
const MAX_REGIONS: usize = 4096;
pub(super) const STYLES: &[&str] = &[
    "transform",
    "filter",
    "backdrop-filter",
    "-webkit-box-reflect",
    "text-shadow",
    "box-shadow",
    "animation-name",
    "transition-duration",
    "background-image",
    "font-size",
    "writing-mode",
    "perspective",
    "rotate",
    "scale",
    "translate",
    "mask-image",
    "mix-blend-mode",
    "text-transform",
    "direction",
    "order",
    "flex-direction",
    "border-image-outset",
    "-webkit-text-stroke-width",
    "list-style-image",
    "outline-width",
    "outline-style",
];

#[derive(PartialEq)]
pub(super) struct PixelPlan {
    pub(super) boxes: Vec<Rect>,
}
struct Run<'a> {
    text: &'a str,
    bounds: Rect,
    fragments: Vec<(Range<usize>, Rect)>,
    pad: f64,
}
struct Region {
    rect: Rect,
    pad: f64,
}

fn rect(a: [f64; 4]) -> Check<Rect> {
    let [x, y, width, height] = a;
    if a.iter().any(|v| !v.is_finite() || v.abs() > 16_777_216.0) || width < 0.0 || height < 0.0 {
        return Err(invalid());
    }
    Ok(Rect {
        x,
        y,
        width,
        height,
    })
}
pub(super) fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let width = (a.x + a.width).min(b.x + b.width) - x;
    let height = (a.y + a.height).min(b.y + b.height) - y;
    (width > 0.0 && height > 0.0).then_some(Rect {
        x,
        y,
        width,
        height,
    })
}
impl PixelPlan {
    pub(super) fn read(
        value: serde_json::Value,
        mask: &Redactor,
        url: &str,
        frames: &Frames<'_>,
        viewport: Rect,
        clip: Rect,
        observed: &Observed,
    ) -> Check<Self> {
        let s = Snapshot::read(value, url, frames, viewport, observed)?;
        let text = |i: usize| s.strings.get(i).map(String::as_str).ok_or_else(invalid);
        let doc = &s.documents[0];
        let (n, l, tb) = (&doc.nodes, &doc.layout, &doc.text_boxes);
        let size = n.parent_index.len();
        let mut cover_subtree = vec![false; size];
        let mut needs_box = vec![false; size];
        let mut seen_box = vec![false; size];
        for node in 0..size {
            let name = text(n.node_name[node])?;
            let parent = n.parent_index[node];
            if (node == 0 && (parent != -1 || name != "#document"))
                || (node > 0 && (parent < 0 || parent as usize >= node))
                || !n.attributes[node].len().is_multiple_of(2)
                || n.attributes[node].len() >= 256
            {
                return Err(invalid());
            }
            let attrs = n.attributes[node]
                .iter()
                .map(|i| text(*i).map(str::to_owned))
                .collect::<Check<Vec<_>>>()?;
            let attr = |key: &str| {
                attrs
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .find(|v| v[0].eq_ignore_ascii_case(key))
                    .map(|v| v[1].as_str())
            };
            if parent >= 0
                && text(n.node_name[parent as usize])? == "STYLE"
                && n.node_value[node] >= 0
            {
                let css = text(n.node_value[node] as usize)?.to_ascii_lowercase();
                if css.contains('@') {
                    return Err(invalid());
                }
            }
            // Native controls, embedded images and inspected child documents have no
            // complete top-document glyph mapping. Cover their entire rendered surface.
            let opaque = matches!(
                name.to_ascii_uppercase().as_str(),
                "IFRAME"
                    | "FRAME"
                    | "IMG"
                    | "CANVAS"
                    | "VIDEO"
                    | "AUDIO"
                    | "SELECT"
                    | "INPUT"
                    | "TEXTAREA"
            ) || n.pseudo_type.at(node).is_some()
                || attr("contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false"));
            let protected = sensitive_reason(name, &attrs).is_some() || opaque;
            needs_box[node] = protected && attr("type") != Some("hidden");
            cover_subtree[node] = protected || (parent >= 0 && cover_subtree[parent as usize]);
        }
        let mut regions = Vec::new();
        let mut runs = Vec::new();
        let mut run_index = vec![None; l.node_index.len()];
        for (index, &node) in l.node_index.iter().enumerate() {
            if node >= size {
                return Err(invalid());
            }
            let b = rect(l.bounds[index])?;
            seen_box[node] |= b.width > 0.0 && b.height > 0.0;
            if n.node_type[node] == 9 {
                continue;
            }
            let css = &l.styles[index];
            if css.len() != STYLES.len() {
                return Err(invalid());
            }
            let style = |i: usize| text(css[i]);
            if [0, 1, 2, 3, 4, 5, 6, 11, 12, 13, 14]
                .iter()
                .any(|i| !style(*i).is_ok_and(|v| v == "none"))
                || style(7)?.split(',').any(|v| v.trim() != "0s")
                || style(10)? != "horizontal-tb"
                || style(16)? != "normal"
                || style(17)? != "none"
                || style(18)? != "ltr"
                || style(19)? != "0"
                || matches!(style(20)?, "row-reverse" | "column-reverse")
                || style(21)?
                    .split_ascii_whitespace()
                    .any(|v| !matches!(v, "0" | "0px"))
                || style(22)? != "0px"
                || style(23)? != "none"
                // Chromium returns the computed initial width even for outline-style:none.
                // Only a painted outline can extend beyond the sampled layout rectangle.
                || (style(24)? != "0px" && style(25)? != "none")
            {
                return Err(invalid());
            }
            let font = style(9)?
                .strip_suffix("px")
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 256.0)
                .ok_or_else(invalid)?;
            if cover_subtree[node] || style(8)? != "none" || style(15)? != "none" {
                regions.push(Region { rect: b, pad: 2.0 });
            }
            if n.node_type[node] == 3
                && l.text[index] == -1
                && n.node_value[node] >= 0
                && !text(n.node_value[node] as usize)?.trim().is_empty()
            {
                return Err(invalid());
            }
            let native_value = n
                .input_value
                .at(node)
                .or_else(|| n.text_value.at(node))
                .map(text)
                .transpose()?;
            let label = if l.text[index] != -1 {
                Some(text(
                    usize::try_from(l.text[index]).map_err(|_| invalid())?,
                )?)
            } else if matches!(text(n.node_name[node])?, "INPUT" | "TEXTAREA") {
                // Include the displayed value or placeholder when a match continues
                // into a neighboring layout run. The control itself is already covered.
                if native_value.is_none_or(str::is_empty) {
                    n.attributes[node]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .find_map(|a| {
                            text(a[0])
                                .ok()
                                .filter(|k| k.eq_ignore_ascii_case("placeholder"))
                                .map(|_| a[1])
                        })
                        .map(text)
                        .transpose()?
                } else {
                    native_value
                }
            } else {
                None
            };
            if let Some(label) = label
                && !label.is_empty()
            {
                if b.width <= 0.0 || b.height <= 0.0 {
                    return Err(invalid());
                }
                run_index[index] = Some(runs.len());
                runs.push(Run {
                    text: label,
                    bounds: b,
                    fragments: Vec::new(),
                    pad: font + 1.0,
                });
            }
        }
        if needs_box
            .iter()
            .zip(&seen_box)
            .any(|(needed, seen)| *needed && !*seen)
        {
            return Err(invalid());
        }
        for (i, &layout) in tb.layout_index.iter().enumerate() {
            let Some(Some(run)) = run_index.get(layout) else {
                return Err(invalid());
            };
            let r = &mut runs[*run];
            let end = tb.start[i].checked_add(tb.length[i]).ok_or_else(invalid)?;
            let b = rect(tb.bounds[i])?;
            if b.width <= 0.0 || b.height <= 0.0 {
                return Err(invalid());
            }
            r.fragments.push((tb.start[i]..end, b));
        }
        let total = runs
            .iter()
            .try_fold(0usize, |n, r| n.checked_add(r.text.len() + 1))
            .ok_or_else(invalid)?;
        if total >= MAX_TEXT {
            return Err(invalid());
        }
        for run in &mut runs {
            let mut utf16 = Vec::with_capacity(run.text.len() + 1);
            for (byte, c) in run.text.char_indices() {
                utf16.push(Some(byte));
                if c.len_utf16() == 2 {
                    utf16.push(None);
                }
            }
            utf16.push(Some(run.text.len()));
            for (range, _) in &mut run.fragments {
                let begin = utf16
                    .get(range.start)
                    .copied()
                    .flatten()
                    .ok_or_else(invalid)?;
                let end = utf16
                    .get(range.end)
                    .copied()
                    .flatten()
                    .ok_or_else(invalid)?;
                if end <= begin {
                    return Err(invalid());
                }
                *range = begin..end;
            }
            run.fragments.sort_by_key(|(r, _)| r.start);
            if run.fragments.windows(2).any(|p| p[0].0.end > p[1].0.start) {
                run.fragments.clear();
            }
        }
        for separator in ["", " ", "\n"] {
            match_runs(&runs, mask, separator, &mut regions)?;
        }
        for r in &runs {
            for span in mask.find(r.text) {
                mark(r, span.range, &mut regions)?;
            }
        }
        let mut boxes = Vec::new();
        let mut seen = BTreeSet::new();
        for Region { rect: b, pad } in regions {
            let wide = Rect {
                x: b.x - pad,
                y: b.y - pad,
                width: b.width + 2.0 * pad,
                height: b.height + 2.0 * pad,
            };
            if let Some(hit) = intersect(wide, clip)
                && seen.insert([
                    hit.x.to_bits(),
                    hit.y.to_bits(),
                    hit.width.to_bits(),
                    hit.height.to_bits(),
                ])
            {
                if boxes.len() >= MAX_REGIONS {
                    return Err(invalid());
                }
                boxes.push(hit);
            }
        }
        Ok(Self { boxes })
    }
}

fn mark(run: &Run<'_>, bytes: Range<usize>, regions: &mut Vec<Region>) -> Check<()> {
    let (start, end) = (bytes.start, bytes.end);
    let mut covered = start;
    let first = run.fragments.partition_point(|(r, _)| r.end <= start);
    for (r, b) in &run.fragments[first..] {
        if r.start >= end {
            break;
        }
        if start < r.end {
            regions.push(Region {
                rect: *b,
                pad: run.pad,
            });
            if r.start <= covered {
                covered = covered.max(r.end);
            }
        }
    }
    if covered < end {
        regions.push(Region {
            rect: run.bounds,
            pad: run.pad,
        });
    }
    if regions.len() > 8 * MAX_REGIONS {
        return Err(invalid());
    }
    Ok(())
}
fn match_runs(
    runs: &[Run<'_>],
    mask: &Redactor,
    separator: &str,
    regions: &mut Vec<Region>,
) -> Check<()> {
    let mut joined = String::new();
    let mut starts = Vec::with_capacity(runs.len());
    for r in runs {
        if !starts.is_empty() {
            joined.push_str(separator)
        }
        starts.push(joined.len());
        joined.push_str(r.text);
    }
    let mut first = 0;
    for span in mask.find(&joined) {
        while first < runs.len() && starts[first] + runs[first].text.len() <= span.range.start {
            first += 1;
        }
        for i in first..runs.len() {
            if starts[i] >= span.range.end {
                break;
            }
            let len = runs[i].text.len();
            let start = span.range.start.saturating_sub(starts[i]);
            let end = len.min(span.range.end - starts[i]);
            if start < end {
                mark(&runs[i], start..end, regions)?;
            }
        }
    }
    Ok(())
}
