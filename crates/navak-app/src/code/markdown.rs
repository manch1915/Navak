//! Code blocks of answers: the markdown state hands fenced and indented
//! code to [`parse_fence`] instead of building its own block, and the row
//! draws it with [`super::view`].
//!
//! The parser runs on the markdown state's background thread, as part of
//! its incremental parse: a growing answer re-parses only its last block, so
//! only a block still being written is handed over again.

use gpui_kit::component::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, markdown_ast,
};
use gpui_kit::{App, IntoElement as _, SharedString, Window};

use super::store::CodeKey;
use super::view::{self, Block, CodeShared};
use crate::feed::EntryId;
use crate::i18n::FeedStrings;
use crate::theme::NavakTokens;

/// Name of the markdown node of a code block.
pub const NODE: &str = "navak-code";

/// Revision of the parser configuration: equal on every frame, so handing
/// the state a fresh set of extensions does not make it parse again.
const PARSER_REVISION: u64 = 1;

/// A code block as parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fence {
    /// The language of the fence; empty when none.
    pub lang: SharedString,
    /// The code, without the fences.
    pub code: SharedString,
    /// The closing fence is there (or the block is indented code).
    pub closed: bool,
}

/// Parses a code node into a [`Fence`]; any other node is left to the
/// markdown state.
pub fn parse_fence(
    node: &markdown_ast::Node,
    cx: &MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    let markdown_ast::Node::Code(code) = node else {
        return None;
    };
    let raw = code
        .position
        .as_ref()
        .and_then(|at| cx.source().get(at.start.offset..at.end.offset))
        .unwrap_or_default();
    let fence = Fence {
        lang: code.lang.clone().unwrap_or_default().into(),
        code: code.value.clone().into(),
        closed: is_closed(raw, &code.value),
    };
    let text = fence.code.clone();
    Some(
        MarkdownNode::new(NODE, fence)
            .text(text)
            .markdown(raw.to_owned()),
    )
}

/// Whether the source of a code node has its closing fence; indented code
/// has none and is complete as it stands. `code` is the node's value.
///
/// The parser drops the closing fence from the value, so the block is open
/// exactly when the last line of its source is the last line of its value:
/// that line, minus what the container puts in front of it (a quote's `>`,
/// a list's indent), is code. A closing fence never ends with the value's
/// last line behind such a prefix, since it holds fence characters.
pub fn is_closed(raw: &str, code: &str) -> bool {
    let Some(mark) = raw.trim_start().chars().next() else {
        return true;
    };
    if !matches!(mark, '`' | '~') {
        return true;
    }
    // An open fence at the end of the text keeps the line ending after
    // its last line in the source; the value does not.
    let raw = strip_line_ending(raw);
    let Some(raw_last) = last_line(raw) else {
        // The opening fence alone.
        return false;
    };
    let code_last = last_line(code).unwrap_or(code);
    let Some(prefix) = raw_last.strip_suffix(code_last) else {
        return true;
    };
    !prefix.chars().all(|c| c == '>' || c.is_whitespace())
}

fn strip_line_ending(text: &str) -> &str {
    text.strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .or_else(|| text.strip_suffix('\r'))
        .unwrap_or(text)
}

/// The text after the last line ending, if there is one.
fn last_line(text: &str) -> Option<&str> {
    text.rfind(['\n', '\r']).map(|at| &text[at + 1..])
}

/// Extensions for the text of row `entry`: code blocks drawn by Navak.
pub fn extensions(
    entry: EntryId,
    t: &NavakTokens,
    s: &'static FeedStrings,
    shared: &CodeShared,
) -> MarkdownExtensions {
    let tokens = *t;
    let shared = shared.clone();
    MarkdownExtensions::default()
        .parser_revision(PARSER_REVISION)
        .block_parser(parse_fence)
        .block_renderer(
            NODE,
            move |node: &MarkdownNode, _: &mut Window, cx: &mut App| {
                let Some(fence) = node.data::<Fence>() else {
                    return gpui_kit::div().into_any_element();
                };
                let at = node.source_range().map_or(0, |range| range.start);
                let label = (!fence.lang.is_empty()).then(|| fence.lang.clone());
                view::render(
                    &tokens,
                    s,
                    &shared,
                    Block {
                        key: CodeKey { entry, at },
                        lang: fence.lang.clone(),
                        label,
                        code: fence.code.clone(),
                        closed: fence.closed,
                        first_line: None,
                        header: true,
                    },
                    cx,
                )
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fence_is_closed_only_by_a_closing_fence() {
        assert!(is_closed("```rust\nfn a() {}\n```", "fn a() {}"));
        assert!(is_closed("````\n```\n````", "```"));
        assert!(!is_closed("```rust\nfn a() {}\n", "fn a() {}"));
        assert!(!is_closed("```rust", ""));
        assert!(
            !is_closed("````\n```", "```"),
            "a shorter fence does not close"
        );
        assert!(is_closed("~~~\nx\n~~~", "x"));
        assert!(is_closed("    indented code", "indented code"));
    }

    /// Source ranges and values as the markdown parser gives them for a
    /// whole document.
    #[test]
    fn closing_follows_the_parser_in_quotes_indents_and_line_endings() {
        // `> ~~~rust\n> let x = 1;\n> ~~~`: closed inside a quote.
        assert!(is_closed("~~~rust\n> let x = 1;\n> ~~~", "let x = 1;"));
        // `> ~~~rust\n> let x = 1;\n`: still open.
        assert!(!is_closed("~~~rust\n> let x = 1;\n", "let x = 1;"));
        // Four spaces in: code, not a closing fence.
        assert!(!is_closed(
            "~~~rust\nlet x = 1;\n    ~~~",
            "let x = 1;\n    ~~~"
        ));
        // Lines ended by CR alone.
        assert!(is_closed("~~~rust\rlet x = 1;\r~~~", "let x = 1;"));
        // A shorter fence inside a list item, CRLF.
        assert!(is_closed("~~~~rust\r\n  x\r\n  ~~~\r\n  ~~~~", "x\r\n~~~"));
        // A blank last line before the fence, and one still being written.
        assert!(is_closed("~~~\nx\n\n~~~", "x\n"));
        assert!(!is_closed("~~~\nx\n\n", "x\n"));
        assert!(is_closed("~~~\n~~~", ""));
        assert!(!is_closed("~~~\n", ""));
        // Indented by two in a list item.
        assert!(!is_closed("```\n  a\n", "a"));
        assert!(is_closed("```\n  a\n  ```", "a"));
    }
}
