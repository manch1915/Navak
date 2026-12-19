//! What the feed puts on the clipboard, read from the model rather than
//! from the screen.
//!
//! - **A row's text** ([`row_text`]) is what the row shows, as plain text:
//!   what the user sent, the answer's markdown source (code inside it as
//!   written, without line numbers or icons), the reasoning when it is open,
//!   and a tool card as its header line plus, when open, its input and its
//!   output. Rows that only frame the feed (the end of a turn, a compaction
//!   mark) give nothing.
//! - **A selection** ([`FeedSelection`]) is two points, each a row by its
//!   model id and a character offset in that row's text: never a copy of
//!   the text. A page of history added on top does not move it, a growing
//!   answer does not cut it, and rows the list does not draw are copied all
//!   the same ([`selection_copy`]), up to [`COPY_LIMIT_BYTES`]; a tool's
//!   output as its card shows it.
//! - **A block** ([`block_text`]) is the one thing a row holds: a message,
//!   an answer, a tool's output, an edit's diff, a written file. An output
//!   the engine shortened says so at its end.

use std::ops::RangeInclusive;

use navak_core::event::Truncation;

use super::row;
use super::tool_body;
use crate::feed::{EntryId, EntryView, Feed, ToolCard, ToolKind};
use crate::i18n::FeedStrings;
use crate::secrets::Masker;

/// An offset that stands for the end of a row's text, however long it grows.
pub const END: usize = usize::MAX;

/// What goes between the texts of two rows.
pub const ROW_SEPARATOR: &str = "\n\n";

/// A place in the feed: a row and a character offset in its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedPoint {
    /// The row, by the model's id.
    pub entry: EntryId,
    /// Characters (not bytes) from the start of the row's text; [`END`] for
    /// its end.
    pub offset: usize,
}

/// One end of a selection, with the row it was last seen at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct End {
    point: FeedPoint,
    /// Where the row was when last seen: a streamed row is replaced by its
    /// finished one in the same place, under another id.
    seen_at: usize,
}

/// Selected text of the feed. See the module documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedSelection {
    /// From `anchor` to `head`, in either order.
    Range {
        /// Where the selection started.
        anchor: FeedPointAt,
        /// Where it ends now.
        head: FeedPointAt,
    },
    /// Everything loaded, including what streams in after.
    All,
}

/// A [`FeedPoint`] that keeps up with a row replaced in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedPointAt(End);

impl FeedPointAt {
    /// `point`, its row now at `index`.
    pub fn new(point: FeedPoint, index: usize) -> Self {
        Self(End {
            point,
            seen_at: index,
        })
    }

    /// The point.
    pub fn point(self) -> FeedPoint {
        self.0.point
    }

    /// The row's index now.
    fn index(self, feed: &Feed) -> Option<usize> {
        feed.index_of(self.0.point.entry)
    }

    /// Follows the row: its index when it is still there, otherwise the row
    /// that took its place.
    fn refresh(&mut self, feed: &Feed) {
        if let Some(index) = self.index(feed) {
            self.0.seen_at = index;
        } else if let Some(entry) = feed
            .id_at(self.0.seen_at)
            .or_else(|| feed.len().checked_sub(1).and_then(|last| feed.id_at(last)))
        {
            self.0.point.entry = entry;
            self.0.seen_at = self.0.seen_at.min(feed.len().saturating_sub(1));
        }
    }
}

/// The ordered ends of a selection: first row and offset, last row and
/// offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// The first row selected.
    pub first: usize,
    /// Characters of it left out.
    pub first_offset: usize,
    /// The last row selected.
    pub last: usize,
    /// Characters of it taken ([`END`]: all).
    pub last_offset: usize,
}

impl FeedSelection {
    /// From `anchor` to `head`, at the rows they are now.
    pub fn between(feed: &Feed, anchor: FeedPoint, head: FeedPoint) -> Option<Self> {
        Some(Self::Range {
            anchor: FeedPointAt::new(anchor, feed.index_of(anchor.entry)?),
            head: FeedPointAt::new(head, feed.index_of(head.entry)?),
        })
    }

    /// Whole rows from `anchor` to `head`, either way round.
    pub fn rows(feed: &Feed, anchor: EntryId, head: EntryId) -> Option<Self> {
        let (a, h) = (feed.index_of(anchor)?, feed.index_of(head)?);
        let (anchor_offset, head_offset) = if h >= a { (0, END) } else { (END, 0) };
        Self::between(
            feed,
            FeedPoint {
                entry: anchor,
                offset: anchor_offset,
            },
            FeedPoint {
                entry: head,
                offset: head_offset,
            },
        )
    }

    /// The row a keyboard extension grows from: the anchor's.
    pub fn anchor(&self) -> Option<EntryId> {
        match self {
            Self::Range { anchor, .. } => Some(anchor.point().entry),
            Self::All => None,
        }
    }

    /// The row a selection made by the mouse or the keyboard ends at now.
    pub fn head(&self) -> Option<EntryId> {
        match self {
            Self::Range { head, .. } => Some(head.point().entry),
            Self::All => None,
        }
    }

    /// Keeps the ends on their rows as the model changes: call when the
    /// model's rows changed. Two lookups.
    pub fn refresh(&mut self, feed: &Feed) {
        if let Self::Range { anchor, head } = self {
            anchor.refresh(feed);
            head.refresh(feed);
        }
    }

    /// The selection in feed order, or `None` when the feed is empty or an
    /// end is no longer in it.
    pub fn bounds(&self, feed: &Feed) -> Option<Bounds> {
        let last_row = feed.len().checked_sub(1)?;
        match self {
            Self::All => Some(Bounds {
                first: 0,
                first_offset: 0,
                last: last_row,
                last_offset: END,
            }),
            Self::Range { anchor, head } => {
                let a = (anchor.index(feed)?, anchor.point().offset);
                let h = (head.index(feed)?, head.point().offset);
                let (start, end) = if a <= h { (a, h) } else { (h, a) };
                Some(Bounds {
                    first: start.0,
                    first_offset: start.1,
                    last: end.0,
                    last_offset: end.1,
                })
            }
        }
    }

    /// The rows the selection touches, for painting them.
    pub fn row_span(&self, feed: &Feed) -> Option<RangeInclusive<usize>> {
        self.bounds(feed).map(|b| b.first..=b.last)
    }
}

/// The part of `text` from character `start` to character `end` ([`END`]
/// or past the end: to the end).
pub fn char_slice(text: &str, start: usize, end: usize) -> &str {
    if start >= end {
        return "";
    }
    let byte = |chars: usize| {
        if chars == END {
            return text.len();
        }
        text.char_indices()
            .nth(chars)
            .map_or(text.len(), |(at, _)| at)
    };
    let from = byte(start);
    let to = byte(end).max(from);
    &text[from..to]
}

/// Characters in `text` before byte `at` (rounded down to a character).
pub fn chars_before(text: &str, at: usize) -> usize {
    text.char_indices().take_while(|&(i, _)| i < at).count()
}

/// The text of the selection, rows in feed order, `ROW_SEPARATOR` between
/// them, with tools' outputs as their previews and no limit. Walks the
/// selected rows only.
pub fn selected_text(feed: &Feed, selection: &FeedSelection, s: &FeedStrings) -> String {
    selection_copy(feed, selection, |_| None, s, usize::MAX, &Masker::off()).text
}

/// Bytes of selected text put on the clipboard at most. See
/// `docs/DECISIONS.md`.
pub const COPY_LIMIT_BYTES: usize = 4 << 20;

/// A tool call's whole output as fetched, when its card shows it.
pub type WholeOutput<'a> = Option<(&'a str, Option<Truncation>)>;

/// What copying the selection gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionCopy {
    /// The text for the clipboard.
    pub text: String,
    /// The selection was longer than the limit; the text says so at its
    /// end.
    pub cut: bool,
}

/// The selection for the clipboard: rows in feed order, `ROW_SEPARATOR`
/// between them, a tool's output as `whole` gives it for its call (what its
/// card shows) or else its preview. Written into one buffer as the rows are
/// walked, and the walk stops at `limit` bytes: the rest is not read, and a
/// last line says only part was copied.
pub fn selection_copy<'w>(
    feed: &Feed,
    selection: &FeedSelection,
    whole: impl Fn(&str) -> WholeOutput<'w>,
    s: &FeedStrings,
    limit: usize,
    masker: &Masker,
) -> SelectionCopy {
    let mut text = String::new();
    let Some(bounds) = selection.bounds(feed) else {
        return SelectionCopy { text, cut: false };
    };
    let mut cut = false;
    for index in bounds.first..=bounds.last {
        let row = row_text_with(feed, index, &whole, s, masker);
        let start = if index == bounds.first {
            bounds.first_offset
        } else {
            0
        };
        let end = if index == bounds.last {
            bounds.last_offset
        } else {
            END
        };
        let piece = char_slice(&row, start, end).trim_end_matches(['\n', '\r']);
        if piece.trim().is_empty() {
            continue;
        }
        let separator = if text.is_empty() { "" } else { ROW_SEPARATOR };
        let room = limit.saturating_sub(text.len() + separator.len());
        if piece.len() > room {
            let fits = floor_char_boundary(piece, room);
            if !fits.is_empty() {
                text.push_str(separator);
                text.push_str(fits);
            }
            cut = true;
            break;
        }
        text.push_str(separator);
        text.push_str(piece);
    }
    if cut {
        let note = s
            .selection_cut
            .replace("{size}", &row::kib(s, limit as u64));
        text.push_str(&format!("\n[{}]", s.copy_partial.replace("{note}", &note)));
    }
    SelectionCopy { text, cut }
}

/// The longest start of `text` within `bytes` bytes that ends on a
/// character.
fn floor_char_boundary(text: &str, bytes: usize) -> &str {
    let mut at = bytes.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    &text[..at]
}

/// The text of row `index`, as a selection takes it, with tools' outputs
/// as their previews. See the module documentation.
pub fn row_text(feed: &Feed, index: usize, s: &FeedStrings) -> String {
    row_text_with(feed, index, &|_: &str| None, s, &Masker::off())
}

/// The text of row `index`; a tool's output as `whole` gives it, else its
/// preview. Masked by `masker`, except the owner's own message.
fn row_text_with<'w>(
    feed: &Feed,
    index: usize,
    whole: &impl Fn(&str) -> WholeOutput<'w>,
    s: &FeedStrings,
    masker: &Masker,
) -> String {
    let open = feed.is_expanded(index);
    let text = match feed.entry(index) {
        Some(EntryView::User {
            text, truncated, ..
        }) => return with_cut(text.to_owned(), truncated, s),
        Some(EntryView::AgentText { text, streaming }) => live(text, streaming, masker).to_owned(),
        Some(EntryView::Thinking { text, streaming }) => {
            let text = live(text, streaming, masker);
            if open {
                format!("{}\n{text}", s.thinking)
            } else {
                s.thinking.to_owned()
            }
        }
        Some(EntryView::Tool(tool)) => {
            let mut parts = vec![header_line(&tool, s)];
            if open {
                parts.extend(input_text(&tool));
                if shows_output(&tool) {
                    parts.extend(output_text(&tool, whole(tool.id), s).map(|copy| copy.text));
                }
            }
            parts.join("\n")
        }
        Some(EntryView::TurnEnd(_) | EntryView::Compacted | EntryView::Unknown { .. }) | None => {
            String::new()
        }
    };
    masker.mask_owned(text)
}

/// A growing text as far as it is shown: its unfinished last word may be
/// the start of a secret no rule knows yet (`crate::secrets::live_cut`).
fn live<'a>(text: &'a str, streaming: bool, masker: &Masker) -> &'a str {
    if streaming && masker.is_on() {
        text.get(..crate::secrets::live_cut(text))
            .unwrap_or_default()
    } else {
        text
    }
}

/// What copying one block gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockCopy {
    /// The text for the clipboard.
    pub text: String,
    /// Only part of the block was there to copy; the text says so at its
    /// end.
    pub partial: bool,
}

/// The block of row `index` for the clipboard; `whole` is the fetched whole
/// output of its call, when it was read. `None` for a row with nothing to
/// copy.
pub fn block_text(
    feed: &Feed,
    index: usize,
    whole: Option<(&str, Option<Truncation>)>,
    s: &FeedStrings,
    masker: &Masker,
) -> Option<BlockCopy> {
    let mut copy = match feed.entry(index)? {
        EntryView::User {
            text, truncated, ..
        } => {
            // The owner's own words, as he wrote them.
            let copy = BlockCopy {
                text: with_cut(text.to_owned(), truncated, s),
                partial: truncated.is_some(),
            };
            return (!copy.text.trim().is_empty()).then_some(copy);
        }
        EntryView::AgentText { text, streaming } | EntryView::Thinking { text, streaming } => {
            BlockCopy {
                text: live(text, streaming, masker).to_owned(),
                partial: false,
            }
        }
        EntryView::Tool(tool) => tool_block(&tool, whole, s)?,
        EntryView::TurnEnd(_) | EntryView::Compacted | EntryView::Unknown { .. } => return None,
    };
    copy.text = masker.mask_owned(copy.text);
    (!copy.text.trim().is_empty()).then_some(copy)
}

/// A tool card's block: what was written or changed for a file, else its
/// output, else (still running) its input.
fn tool_block(
    tool: &ToolCard<'_>,
    whole: Option<(&str, Option<Truncation>)>,
    s: &FeedStrings,
) -> Option<BlockCopy> {
    let kind = tool.summary().kind;
    let failed = tool.is_error();
    if !failed && matches!(kind, ToolKind::Edit | ToolKind::Write) {
        return input_text(tool).map(|text| BlockCopy {
            text,
            partial: false,
        });
    }
    output_text(tool, whole, s).or_else(|| {
        input_text(tool).map(|text| BlockCopy {
            text,
            partial: false,
        })
    })
}

/// The card's header as one line: the verb and what it worked on.
fn header_line(tool: &ToolCard<'_>, s: &FeedStrings) -> String {
    let summary = tool.summary();
    let verb = row::tool_verb(s, summary.kind, tool.name.unwrap_or_default());
    let subject = match summary.kind {
        ToolKind::Read | ToolKind::Edit | ToolKind::Write => tool_body::path(tool)
            .map(|p| p.trim().to_owned())
            .unwrap_or(summary.subject),
        _ => summary.subject,
    };
    if subject.is_empty() {
        verb.to_owned()
    } else {
        format!("{verb}: {subject}")
    }
}

/// What the card shows above its output, as text.
fn input_text(tool: &ToolCard<'_>) -> Option<String> {
    let input = tool.input;
    let field = |name: &str| input?.get(name)?.as_str();
    match tool.summary().kind {
        ToolKind::Command => field("command").map(|c| format!("$ {}", c.trim())),
        ToolKind::Fetch => field("url").map(str::to_owned),
        ToolKind::Write => field("content").map(str::to_owned),
        ToolKind::Edit => input.map(diff_text).filter(|d| !d.is_empty()),
        ToolKind::Mcp | ToolKind::Other | ToolKind::Todo => input
            .filter(|i| i.as_object().is_some_and(|o| !o.is_empty()))
            .and_then(|i| serde_json::to_string_pretty(i).ok()),
        ToolKind::Read | ToolKind::Search | ToolKind::Subagent => None,
    }
    .or_else(|| tool.partial_input.map(str::to_owned))
    .filter(|text| !text.is_empty())
}

/// An edit as a diff without line numbers: each replaced piece as its old
/// lines with `-` and its new lines with `+`.
fn diff_text(input: &serde_json::Value) -> String {
    let mut out = Vec::new();
    for (old, new) in row::edit_pairs(input) {
        out.extend(old.lines().map(|line| format!("-{line}")));
        out.extend(new.lines().map(|line| format!("+{line}")));
    }
    out.join("\n")
}

/// Whether an open card shows its output, as the card does.
fn shows_output(tool: &ToolCard<'_>) -> bool {
    let summary = tool.summary();
    let read = tool
        .result
        .as_ref()
        .filter(|r| !r.is_error && r.truncated.is_none())
        .and_then(|r| row::numbered_range(r.content));
    tool_body::shows_output(&summary, tool, read) || summary.kind == ToolKind::Read
}

/// The call's output: the fetched whole when there is one, else the
/// preview; a file read without its line numbers. A shortened output ends
/// with a line saying how much of it this is.
fn output_text(
    tool: &ToolCard<'_>,
    whole: Option<(&str, Option<Truncation>)>,
    s: &FeedStrings,
) -> Option<BlockCopy> {
    let result = tool.result.as_ref()?;
    let (content, cut) = whole.unwrap_or((result.content, result.truncated));
    let text = if tool.summary().kind == ToolKind::Read && !result.is_error && cut.is_none() {
        row::numbered_file(content).map_or_else(|| content.to_owned(), |file| file.code)
    } else {
        content.trim_end().to_owned()
    };
    if text.is_empty() {
        return None;
    }
    let partial = cut.is_some();
    let text = match cut {
        Some(cut) => format!(
            "{text}\n[{}]",
            s.copy_partial
                .replace("{note}", &row::cut_note(s, content.len(), cut))
        ),
        None => text,
    };
    Some(BlockCopy { text, partial })
}

fn with_cut(text: String, truncated: Option<Truncation>, s: &FeedStrings) -> String {
    match truncated {
        Some(cut) => {
            let note = row::cut_note(s, text.len(), cut);
            format!("{text}\n[{}]", s.copy_partial.replace("{note}", &note))
        }
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use navak_core::event::AgentEvent;
    use serde_json::json;

    use super::*;
    use crate::feed::tests::{
        answer, call, live, opened, page, result, text_delta, thought, turn_end, user,
    };
    use crate::i18n::Language;

    fn s() -> &'static FeedStrings {
        &Language::English.strings().feed
    }

    fn point(feed: &Feed, row: usize, offset: usize) -> FeedPoint {
        FeedPoint {
            entry: feed.id_at(row).unwrap_or(EntryId(u32::MAX)),
            offset,
        }
    }

    fn select(feed: &Feed, from: (usize, usize), to: (usize, usize)) -> FeedSelection {
        FeedSelection::between(feed, point(feed, from.0, from.1), point(feed, to.0, to.1))
            .unwrap_or_else(|| panic!("rows {from:?} and {to:?} exist"))
    }

    /// 0 user, 1 answer with code, 2 Bash card, 3 end of turn, 4 user.
    fn sample() -> Feed {
        opened(vec![
            user("u1", "Привет, мир 👋"),
            answer("a1", "Вот код:\n\n```rust\nfn main() {}\n```\n"),
            call("c1", "t1", "Bash", json!({ "command": "cargo test" })),
            result("t1", "test ok\n", false),
            turn_end(Some("e1")),
            user("u2", "Дальше 🚀 ещё"),
        ])
    }

    #[test]
    fn rows_join_in_feed_order_with_a_blank_line_and_code_as_written() {
        let feed = sample();
        let text = selected_text(&feed, &FeedSelection::All, s());
        assert_eq!(
            text,
            "Привет, мир 👋\n\nВот код:\n\n```rust\nfn main() {}\n```\n\nRan: cargo test\n\nДальше 🚀 ещё"
        );
    }

    #[test]
    fn a_backwards_selection_gives_the_same_text() {
        let feed = sample();
        let forward = selected_text(&feed, &select(&feed, (0, 7), (4, 6)), s());
        let backward = selected_text(&feed, &select(&feed, (4, 6), (0, 7)), s());
        assert_eq!(forward, backward);
        assert!(forward.starts_with(" мир 👋\n\n"), "{forward}");
        assert!(forward.ends_with("Дальше"), "{forward}");
    }

    #[test]
    fn ends_inside_cyrillic_and_emoji_cut_on_characters() {
        let feed = sample();
        // "Привет, мир 👋": the emoji is character 12.
        assert_eq!(
            selected_text(&feed, &select(&feed, (0, 12), (0, 13)), s()),
            "👋"
        );
        // From after the emoji of row 4 ("Дальше 🚀 ещё", character 7) back.
        let text = selected_text(&feed, &select(&feed, (4, 8), (0, 11)), s());
        assert!(text.starts_with(" 👋\n\n"), "{text:?}");
        assert!(text.ends_with("Дальше 🚀"), "{text:?}");
        // Offsets past the end are the end, never a panic.
        assert_eq!(
            selected_text(&feed, &select(&feed, (0, 13), (0, 999)), s()),
            ""
        );
        assert_eq!(char_slice("ёж", 1, END), "ж");
        assert_eq!(char_slice("ёж", 2, 1), "");
        assert_eq!(chars_before("ёж🚀x", "ёж🚀".len()), 3);
    }

    #[test]
    fn a_closed_card_gives_its_header_and_an_open_one_its_input_and_output() {
        let mut feed = sample();
        let whole_rows = select(&feed, (1, 0), (2, END));
        let closed = selected_text(&feed, &whole_rows, s());
        assert!(closed.ends_with("```\n\nRan: cargo test"), "{closed:?}");
        feed.toggle(2);
        let open = selected_text(&feed, &whole_rows, s());
        assert!(
            open.ends_with("Ran: cargo test\n$ cargo test\ntest ok"),
            "{open:?}"
        );
    }

    #[test]
    fn rows_that_only_frame_the_feed_add_nothing() {
        let feed = sample();
        let text = selected_text(&feed, &select(&feed, (3, 0), (3, END)), s());
        assert_eq!(text, "");
        assert_eq!(row_text(&feed, 3, s()), "");
    }

    #[test]
    fn a_page_on_top_leaves_the_selection_on_its_rows() {
        let mut feed = Feed::new();
        feed.open(page(
            vec![user("u3", "третий"), answer("a3", "ответ три")],
            Some("older"),
            Some(0),
        ));
        let selection = select(&feed, (0, 2), (1, 5));
        let before = selected_text(&feed, &selection, s());
        assert_eq!(before, "етий\n\nответ");
        feed.prepend(page(
            vec![user("u1", "раз"), answer("a1", "два"), turn_end(Some("e1"))],
            None,
            None,
        ));
        assert_eq!(feed.len(), 5);
        assert_eq!(selected_text(&feed, &selection, s()), before);
        assert_eq!(selection.row_span(&feed), Some(3..=4));
    }

    #[test]
    fn a_selection_to_the_end_takes_what_streams_in_later() {
        let mut feed = opened(vec![user("u1", "go")]);
        live(&mut feed, [text_delta("Первая часть")]);
        let mut selection = select(&feed, (0, 0), (1, END));
        assert_eq!(selected_text(&feed, &selection, s()), "go\n\nПервая часть");
        live(&mut feed, [text_delta(", вторая 🚀")]);
        selection.refresh(&feed);
        assert_eq!(
            selected_text(&feed, &selection, s()),
            "go\n\nПервая часть, вторая 🚀"
        );
        // A fixed end stays where it was in the growing text.
        let fixed = select(&feed, (1, 0), (1, 6));
        live(&mut feed, [text_delta(" и третья")]);
        assert_eq!(selected_text(&feed, &fixed, s()), "Первая");
    }

    #[test]
    fn an_end_on_a_streamed_row_follows_it_into_the_finished_one() {
        let mut feed = opened(vec![user("u1", "go")]);
        live(&mut feed, [text_delta("Готово: всё")]);
        let mut selection = select(&feed, (0, 0), (1, 6));
        let streamed = feed.id_at(1);
        live(&mut feed, [answer("a1", "Готово: всё")]);
        selection.refresh(&feed);
        assert_eq!(feed.len(), 2);
        assert_eq!(
            selected_text(&feed, &selection, s()),
            "go\n\nГотово",
            "the streamed row {streamed:?} became {:?}",
            feed.id_at(1)
        );
    }

    #[test]
    fn rows_selected_whole_either_way_take_every_character() {
        let feed = sample();
        let (top, bottom) = (feed.id_at(0), feed.id_at(1));
        let (Some(top), Some(bottom)) = (top, bottom) else {
            panic!("rows");
        };
        let down = FeedSelection::rows(&feed, top, bottom).unwrap_or(FeedSelection::All);
        let up = FeedSelection::rows(&feed, bottom, top).unwrap_or(FeedSelection::All);
        assert_eq!(
            selected_text(&feed, &down, s()),
            selected_text(&feed, &up, s())
        );
        assert!(selected_text(&feed, &up, s()).starts_with("Привет"));
        assert!(selected_text(&feed, &up, s()).ends_with("```"));
    }

    #[test]
    fn a_selection_over_many_rows_copies_every_row_from_the_model() {
        let mut events = Vec::new();
        for n in 0..300 {
            events.push(user(&format!("u{n}"), &format!("вопрос {n}")));
            events.push(answer(&format!("a{n}"), &format!("ответ {n}")));
        }
        let feed = opened(events);
        assert_eq!(feed.len(), 600);
        let selection = select(&feed, (50, 0), (550, END));
        let text = selected_text(&feed, &selection, s());
        assert_eq!(text.split(ROW_SEPARATOR).count(), 501);
        assert!(text.starts_with("вопрос 25\n\nответ 25\n\n"), "{text:.40}");
        assert!(text.ends_with("вопрос 275"));
    }

    #[test]
    fn reasoning_shows_its_text_only_when_open() {
        let mut feed = opened(vec![user("u1", "go"), thought("th1", "думаю")]);
        assert_eq!(row_text(&feed, 1, s()), "Reasoning");
        feed.toggle(1);
        assert_eq!(row_text(&feed, 1, s()), "Reasoning\nдумаю");
    }

    fn cut_result(tool: &str, content: &str, total: u64) -> AgentEvent {
        AgentEvent::ToolResult {
            tool_kind: None,
            tool_use_id: tool.to_owned(),
            content: content.to_owned(),
            is_error: false,
            parent_tool_use_id: None,
            id: Some(format!("u-{tool}")),
            truncated: Some(Truncation {
                total_bytes: total,
                head_bytes: 4,
            }),
            images: Vec::new(),
            tasks: None,
        }
    }

    #[test]
    fn a_shortened_output_says_that_not_all_of_it_was_copied() {
        let feed = opened(vec![
            user("u1", "go"),
            call("c1", "t1", "Bash", json!({ "command": "cargo build" })),
            cut_result("t1", "head…tail", 200_000),
        ]);
        let copy = block_text(&feed, 1, None, s(), &Masker::off());
        let Some(copy) = copy else {
            panic!("a block");
        };
        assert!(copy.partial);
        assert!(copy.text.starts_with("head…tail\n["), "{:?}", copy.text);
        assert!(copy.text.contains("Not all copied"), "{:?}", copy.text);
        // The whole output, once read, is copied as it is.
        let whole = block_text(&feed, 1, Some(("all of it", None)), s(), &Masker::off());
        assert_eq!(
            whole,
            Some(BlockCopy {
                text: "all of it".to_owned(),
                partial: false
            })
        );
    }

    #[test]
    fn blocks_copy_what_the_card_is_about() {
        let feed = opened(vec![
            user("u1", "go"),
            call(
                "c1",
                "t1",
                "Edit",
                json!({ "file_path": "/a.rs", "old_string": "let a = 1;", "new_string": "let a = 2;\nlet b = 3;" }),
            ),
            result("t1", "updated", false),
            call("c2", "t2", "Read", json!({ "file_path": "/b.rs" })),
            result("t2", "     1\u{2192}fn b() {}\n     2\u{2192}// end", false),
            call(
                "c3",
                "t3",
                "Write",
                json!({ "file_path": "/c.rs", "content": "fn c() {}\n" }),
            ),
            result("t3", "written", false),
            call("c4", "t4", "Bash", json!({ "command": "sleep 9" })),
        ]);
        let text = |row| block_text(&feed, row, None, s(), &Masker::off()).map(|copy| copy.text);
        assert_eq!(text(0).as_deref(), Some("go"));
        assert_eq!(
            text(1).as_deref(),
            Some("-let a = 1;\n+let a = 2;\n+let b = 3;")
        );
        assert_eq!(text(2).as_deref(), Some("fn b() {}\n// end\n"));
        assert_eq!(text(3).as_deref(), Some("fn c() {}\n"));
        // Still running: its command.
        assert_eq!(text(4).as_deref(), Some("$ sleep 9"));
    }

    #[test]
    fn a_shortened_message_of_the_user_is_marked() {
        let feed = opened(vec![AgentEvent::UserMessage {
            id: Some("u1".to_owned()),
            text: "начало … конец".to_owned(),
            truncated: Some(Truncation {
                total_bytes: 90_000,
                head_bytes: 12,
            }),
            images: Vec::new(),
        }]);
        let Some(copy) = block_text(&feed, 0, None, s(), &Masker::off()) else {
            panic!("a block");
        };
        assert!(copy.partial);
        assert!(copy.text.starts_with("начало … конец\n["));
        let selected = selected_text(&feed, &FeedSelection::All, s());
        assert_eq!(selected, copy.text);
    }

    #[test]
    fn copying_a_selection_past_the_limit_stops_at_the_limit_and_says_so() {
        // Ten thousand rows of long answers: 160 MB of text selected.
        let long = "ж".repeat(8_000);
        let mut events = Vec::new();
        for n in 0..5_000 {
            events.push(user(&format!("u{n}"), &format!("вопрос {n}")));
            events.push(answer(&format!("a{n}"), &long));
        }
        let feed = opened(events);
        assert_eq!(feed.len(), 10_000);
        let limit = 1 << 20;
        let copy = selection_copy(
            &feed,
            &FeedSelection::All,
            |_| None,
            s(),
            limit,
            &Masker::off(),
        );
        let marker = 200;
        assert!(
            copy.text.len() <= limit + marker,
            "copying the whole feed built {} bytes, past the {limit}-byte limit",
            copy.text.len()
        );
        assert!(copy.cut, "the copy does not say it was cut");
        assert!(copy.text.starts_with("вопрос 0\n\nжж"), "{:.40}", copy.text);
        assert!(
            copy.text.contains("\n[Not all copied. Only the first ")
                && copy.text.ends_with(" of the selection]"),
            "{:?}",
            &copy.text[copy.text.len().saturating_sub(120)..]
        );
        // Within the limit, nothing is cut and nothing is added.
        let small = select(&feed, (0, 0), (1, 3));
        let copy = selection_copy(&feed, &small, |_| None, s(), limit, &Masker::off());
        assert_eq!(
            copy,
            SelectionCopy {
                text: "вопрос 0\n\nжжж".to_owned(),
                cut: false
            }
        );
    }

    #[test]
    fn nothing_selected_in_an_empty_feed() {
        let feed = Feed::new();
        assert_eq!(selected_text(&feed, &FeedSelection::All, s()), "");
        assert_eq!(FeedSelection::All.row_span(&feed), None);
        let _ = turn_end(None);
    }

    #[test]
    fn copying_gives_secrets_masked_but_the_owners_own_message_as_written() {
        let secret = format!("{}_{}{}", "ghp", "aB3dE5fG7hJ9kL1mN3", "pQ5rS7tU9vW1xY3zA5");
        let feed = opened(vec![
            user("u1", &format!("mine {secret}")),
            answer("a1", &format!("here {secret}")),
        ]);
        let masker = Masker::on(navak_redact::Lang::En);
        let all = selection_copy(
            &feed,
            &FeedSelection::All,
            |_| None,
            s(),
            usize::MAX,
            &masker,
        );
        assert_eq!(all.text.matches(&secret).count(), 1, "{}", all.text);
        assert!(all.text.contains("here ‹secret: github-token›"));
        let block = block_text(&feed, 1, None, s(), &masker).map(|copy| copy.text);
        assert_eq!(block.as_deref(), Some("here ‹secret: github-token›"));
        let own = block_text(&feed, 0, None, s(), &masker).map(|copy| copy.text);
        assert_eq!(own, Some(format!("mine {secret}")));
    }
}
