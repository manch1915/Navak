//! Shared tag vocabulary of the native picker and the strict attachment decoder.

const LAYOUT: &[&str] = &[
    "article", "aside", "body", "button", "div", "footer", "h1", "h2", "h3", "h4", "h5", "h6",
    "header", "li", "main", "nav", "ol", "p", "section", "span", "table", "td", "th", "tr", "ul",
];
const TAG_ONLY: &[&str] = &[
    "a", "element", "form", "html", "img", "input", "label", "select", "textarea",
];

/// Only ordinary layout tags can appear inside an excerpt.
pub(crate) fn layout_tag(tag: &str) -> bool {
    LAYOUT.contains(&tag)
}

pub(crate) fn known_tag(tag: &str) -> Option<&'static str> {
    LAYOUT
        .iter()
        .chain(TAG_ONLY)
        .copied()
        .find(|&known| known == tag)
}
