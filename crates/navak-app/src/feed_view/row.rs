//! One row of the feed and the pieces it is made of.
//!
//! Rows stand on the left edge of one centred column, the field under the
//! feed as wide as it: no rail, no nodes. A run of work (reasoning and tool
//! calls) reads as one quiet line ([`activity_text`]); its calls, opened,
//! are flat rows that only fill on hover.

use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, div,
};
use navak_core::event::{Truncation, TurnOutcome, TurnSummary};

use super::ink::{Ink, px_f};
use crate::feed::{Activity, Detail, ToolKind, ToolSummary};
use crate::i18n::FeedStrings;
use crate::theme::{NavakTokens, TextRoleStyle as _, mono_font, px_rems};

/// Height of a tool row.
pub const CARD_ROW_PX: u16 = 26;
/// Height of the line of a folded run.
pub const RUN_LINE_PX: u16 = 20;
/// Small icons in card headers.
pub const ICON_PX: u16 = 14;
/// Widest column of the feed and of the field under it: long lines are
/// hard to follow, and one width keeps the field under the text.
pub const COLUMN_PX: u16 = 760;
/// The least room on either side of the column.
pub const GUTTER_PX: u16 = 36;
/// The gap between two entries of the feed.
pub const ENTRY_GAP_PX: u16 = 14;
/// How far a failed call's output stands in: under the text of its line,
/// past the mark.
pub const FAILED_INSET_PX: u16 = 21;
/// Calls a run's line names before it says how many more there are.
pub const RUN_ITEMS: usize = 6;
/// Lines of a tool output drawn in an open card; the rest is a note.
pub const OUTPUT_LINES: usize = 400;

/// A row's content with the gap to the next row below it, inside the row.
pub fn spaced(_t: &NavakTokens, gap: bool, content: impl IntoElement) -> Div {
    div()
        .w_full()
        .when(gap, |row| row.pb(px_rems(ENTRY_GAP_PX)))
        .child(content)
}

/// One call of a run, as the run's line names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunItem {
    /// What kind of work.
    pub kind: ToolKind,
    /// The file it worked on, or the tool's own name; may be empty.
    pub name: String,
    /// Lines an edit added and removed, once known.
    pub changed: Option<(usize, usize)>,
}

impl RunItem {
    /// The item of a call summarised as `summary`, of tool `tool`.
    pub fn of(summary: &ToolSummary, tool: &str) -> Self {
        let name = match summary.kind {
            ToolKind::Read | ToolKind::Edit | ToolKind::Write => file_name(&summary.subject),
            ToolKind::Mcp | ToolKind::Other => tool.rsplit("__").next().unwrap_or(tool).to_owned(),
            _ => String::new(),
        };
        let changed = match summary.detail {
            Some(Detail::Changed { added, removed }) => Some((added, removed)),
            _ => None,
        };
        Self {
            kind: summary.kind,
            name,
            changed,
        }
    }
}

/// The last part of a path.
fn file_name(path: &str) -> String {
    let path = path.trim();
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned()
}

/// The line of a folded run, in two parts: the lead (how many calls, or
/// the reasoning when there were none) and the list of what the calls did
/// («прочитан client.rs, изменён retry.rs +12 −3, поиск»). `calls` counts
/// every call; failed ones are left out of `items`, since each shows
/// itself under the line.
pub fn run_line_text(
    s: &FeedStrings,
    thoughts: u32,
    calls: usize,
    items: &[RunItem],
) -> (String, String) {
    let thought = (thoughts > 0).then(|| s.phrase(u64::from(thoughts), s.run_thoughts));
    if calls == 0 {
        return (thought.unwrap_or_default(), String::new());
    }
    let lead = s.phrase(calls as u64, s.run_calls);
    let mut parts: Vec<String> = Vec::new();
    if let Some(thought) = thought {
        let mut chars = thought.chars();
        parts.push(match chars.next() {
            Some(first) => first.to_lowercase().chain(chars).collect(),
            None => thought,
        });
    }
    for item in items.iter().take(RUN_ITEMS) {
        let mut word = s.run_items[kind_index(item.kind)].replace("{file}", &item.name);
        if let Some((added, removed)) = item.changed {
            word.push_str(&format!(" +{added} \u{2212}{removed}"));
        }
        parts.push(word.trim().to_owned());
    }
    if items.len() > RUN_ITEMS {
        parts.push(
            s.run_more
                .replace("{n}", &(items.len() - RUN_ITEMS).to_string()),
        );
    }
    (lead, parts.join(", "))
}

/// The place of a kind in the per-kind string tables.
fn kind_index(kind: ToolKind) -> usize {
    match kind {
        ToolKind::Read => 0,
        ToolKind::Edit => 1,
        ToolKind::Write => 2,
        ToolKind::Command => 3,
        ToolKind::Search => 4,
        ToolKind::Fetch => 5,
        ToolKind::Subagent => 6,
        ToolKind::Todo => 7,
        ToolKind::Mcp | ToolKind::Other => 8,
    }
}

/// The line of a folded run: what it did («Думал 1 раз · прочитан 1 файл ·
/// 1 команда»), and apart from it the failures, which carry the error
/// mark. Kinds that did not happen are left out.
pub fn activity_text(s: &FeedStrings, activity: &Activity) -> (String, Option<String>) {
    let parts = [
        (activity.thoughts, s.run_thoughts),
        (activity.reads, s.run_reads),
        (activity.edits, s.run_edits),
        (activity.commands, s.run_commands),
        (activity.searches, s.run_searches),
        (activity.fetches, s.run_fetches),
        (activity.subagents, s.run_subagents),
        (activity.other, s.run_other),
    ];
    let line = parts
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, forms)| s.phrase(u64::from(*n), *forms))
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    let mut chars = line.chars();
    let line = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => line,
    };
    let errors = (activity.errors > 0).then(|| s.phrase(u64::from(activity.errors), s.run_errors));
    (line, errors)
}

pub(crate) fn icon(name: IconName, color: Hsla) -> Icon {
    Icon::new(name).size(px_rems(ICON_PX)).text_color(color)
}

pub(crate) fn caption(t: &NavakTokens, text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_shrink_0()
        .text_role(t.font.caption)
        .tabular_figures()
        .text_color(color)
        .child(text.into())
}

/// The library icon of a kind of work.
pub fn tool_icon(kind: ToolKind) -> IconName {
    match kind {
        ToolKind::Read => IconName::File,
        ToolKind::Edit | ToolKind::Write => IconName::FileText,
        ToolKind::Command => IconName::SquareTerminal,
        ToolKind::Search => IconName::Search,
        ToolKind::Fetch => IconName::Globe,
        ToolKind::Subagent => IconName::Bot,
        ToolKind::Todo => IconName::Check,
        ToolKind::Mcp | ToolKind::Other => IconName::Network,
    }
}

/// The verb of a kind of work; another tool shows its own name.
pub fn tool_verb<'a>(s: &'a FeedStrings, kind: ToolKind, name: &'a str) -> &'a str {
    let index = match kind {
        ToolKind::Read => 0,
        ToolKind::Edit => 1,
        ToolKind::Write => 2,
        ToolKind::Command => 3,
        ToolKind::Search => 4,
        ToolKind::Fetch => 5,
        ToolKind::Subagent => 6,
        ToolKind::Todo => 7,
        ToolKind::Mcp => 8,
        ToolKind::Other => {
            return if name.is_empty() {
                s.tool_result_only
            } else {
                name
            };
        }
    };
    s.tool_verbs[index]
}

/// A size in kilobytes, one decimal under ten.
pub fn kib(s: &FeedStrings, bytes: u64) -> String {
    let kib = bytes as f64 / 1024.;
    let number = if kib < 10. {
        format!("{kib:.1}").replace('.', s.decimal)
    } else {
        crate::i18n::group_digits(kib.round() as u64)
    };
    format!("{number}\u{a0}{}", s.kib)
}

/// The number at the end of a collapsed card, as text.
pub fn detail_text(s: &FeedStrings, detail: Detail) -> String {
    match detail {
        Detail::Lines(n) => s.count(n as u64, s.lines),
        Detail::Matches(n) => s.count(n as u64, s.matches),
        Detail::Steps(n) => s.count(u64::from(n), s.steps),
        Detail::Items(n) => s.count(n as u64, s.items),
        Detail::Files(n) => s.count(u64::from(n), s.files),
        Detail::Bytes(n) => kib(s, n),
        Detail::Changed { added, removed } => format!("+{added} \u{2212}{removed}"),
    }
}

/// The number at the end of a collapsed card.
pub fn detail(t: &NavakTokens, s: &FeedStrings, detail: Detail) -> AnyElement {
    let text = match detail {
        Detail::Lines(n) => s.count(n as u64, s.lines),
        Detail::Matches(n) => s.count(n as u64, s.matches),
        Detail::Steps(n) => s.count(u64::from(n), s.steps),
        Detail::Items(n) => s.count(n as u64, s.items),
        Detail::Files(n) => s.count(u64::from(n), s.files),
        Detail::Bytes(n) => kib(s, n),
        Detail::Changed { added, removed } => {
            return h_flex()
                .flex_shrink_0()
                .gap(t.space.xs)
                .font_family(mono_font())
                .text_size(px_f(11.5))
                .tabular_figures()
                .child(
                    div()
                        .text_color(Ink::of(t).green)
                        .child(format!("+{added}")),
                )
                .child(
                    div()
                        .text_color(Ink::of(t).red)
                        .child(format!("\u{2212}{removed}")),
                )
                .into_any_element();
        }
    };
    caption(t, text, Ink::of(t).muted).into_any_element()
}

/// What a card header shows besides the summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeaderExtras {
    /// Shown instead of the summary's subject: the whole path of a file.
    pub subject: Option<String>,
    /// Short facts before the number: a line range, an exit code, a time.
    pub facts: Vec<String>,
}

/// The header of a tool card.
#[allow(clippy::too_many_arguments)]
pub fn card_header(
    t: &NavakTokens,
    s: &FeedStrings,
    summary: &ToolSummary,
    name: &str,
    open: bool,
    running: bool,
    failed: bool,
    extras: HeaderExtras,
) -> Div {
    let ink = Ink::of(t);
    let verb = tool_verb(s, summary.kind, name).to_owned();
    let subject = extras.subject.unwrap_or_else(|| summary.subject.clone());
    let kind_icon = if running {
        crate::session_status::glyph_at_step(
            crate::session_status::SessionStatus::Working,
            ink.blue_text,
            0,
        )
    } else if failed {
        Icon::new(IconName::CircleX)
            .size(px_rems(13))
            .text_color(ink.red)
            .into_any_element()
    } else {
        icon(tool_icon(summary.kind), ink.muted).into_any_element()
    };
    // A failure's facts (exit code, time) are its only red words, set
    // apart on the right; the rest of its line reads as any other.
    let facts = extras.facts.join(" \u{b7} ");
    // A flat row: no frame, a fill under the pointer. A failed call's line
    // stands bare over its output.
    h_flex()
        .h(px_rems(if failed { 20 } else { CARD_ROW_PX }))
        .when(!failed, |row| {
            row.px(px_rems(8))
                .rounded(px_rems(8))
                .hover(|row| row.bg(ink.raised))
        })
        .when(open && !failed, |row| row.rounded_b_none())
        .gap(px_rems(8))
        .items_center()
        .text_size(px_f(13.))
        .line_height(px_f(19.))
        .text_color(ink.text2)
        .child(kind_icon)
        .child(div().flex_shrink_0().child(verb))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(mono_font())
                .text_size(px_f(12.5))
                .text_color(if failed { ink.text } else { ink.muted })
                .truncate()
                .child(subject),
        )
        .when(!facts.is_empty(), |row| {
            row.child(
                div()
                    .flex_shrink_0()
                    .text_size(px_f(12.))
                    .tabular_figures()
                    .text_color(if failed { ink.red } else { ink.muted })
                    .child(facts),
            )
        })
        .when(running, |row| {
            row.child(
                div()
                    .flex_shrink_0()
                    .text_size(px_f(12.))
                    .text_color(ink.blue_text)
                    .child(s.tool_running),
            )
        })
        .when_some(summary.detail.filter(|_| !failed && !running), |row, d| {
            row.child(detail(t, s, d))
        })
}

/// The frame of a tool row: nothing while closed; open, one sunk block
/// with a hairline frame under its header.
pub fn card(t: &NavakTokens, open: bool) -> Div {
    let ink = Ink::of(t);
    v_flex().rounded(px_rems(10)).when(open, |frame| {
        frame
            .bg(ink.well)
            .border_1()
            .border_color(ink.line)
            .overflow_hidden()
    })
}

/// The frame of a failed call: no box; its line, then its output stood in
/// under it.
pub fn failed_card() -> Div {
    v_flex().gap(px_rems(6))
}

/// A file as `Read` prints it: numbered lines (`    12→text` or
/// `12<tab>text`), without the numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberedFile {
    /// Number of the first line.
    pub first: usize,
    /// Number of the last line.
    pub last: usize,
    /// The lines without their numbers, each ending with a newline.
    pub code: String,
}

/// Reads the numbered lines at the start of a `Read` output; `None` when
/// it does not start with one. Whatever follows them (a note the tool adds)
/// is left out.
pub fn numbered_file(output: &str) -> Option<NumberedFile> {
    let mut first = None;
    let mut last = 0;
    let mut code = String::with_capacity(output.len());
    for (number, text) in numbered_lines(output) {
        first.get_or_insert(number);
        last = number;
        code.push_str(text);
        code.push('\n');
    }
    first.map(|first| NumberedFile { first, last, code })
}

/// The numbers of the first and last lines [`numbered_file`] would read,
/// without building its code.
pub fn numbered_range(output: &str) -> Option<(usize, usize)> {
    let mut lines = numbered_lines(output);
    let (first, _) = lines.next()?;
    Some((first, lines.last().map_or(first, |(last, _)| last)))
}

/// The numbered lines at the start of `output`: number and text.
fn numbered_lines(output: &str) -> impl Iterator<Item = (usize, &str)> {
    output.lines().map_while(|line| {
        let rest = line.trim_start();
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let number = rest[..digits].parse::<usize>().ok()?;
        let text = &rest[digits..];
        let text = text
            .strip_prefix('\t')
            .or_else(|| text.strip_prefix('\u{2192}'))?;
        Some((number, text))
    })
}

/// The exit code a failed command reports on its first line
/// (`Exit code 2`).
pub fn exit_code(output: &str) -> Option<i32> {
    output
        .lines()
        .next()?
        .trim()
        .strip_prefix("Exit code ")?
        .trim()
        .parse()
        .ok()
}

/// The text an edit replaced and what it put in, one pair per edit.
pub fn edit_pairs(input: &serde_json::Value) -> Vec<(&str, &str)> {
    fn pair(v: &serde_json::Value) -> Option<(&str, &str)> {
        Some((
            v.get("old_string")?.as_str()?,
            v.get("new_string")?.as_str()?,
        ))
    }
    match input.get("edits").and_then(serde_json::Value::as_array) {
        Some(edits) => edits.iter().filter_map(pair).collect(),
        None => pair(input).into_iter().collect(),
    }
}

/// The extension of a path, for choosing a grammar.
pub fn extension(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.').map_or("", |(_, ext)| ext)
}

/// A duration in seconds, one decimal under a minute, else minutes and
/// seconds.
pub fn duration(s: &FeedStrings, ms: i64) -> String {
    let seconds = ms as f64 / 1000.;
    if seconds < 60. {
        format!(
            "{}\u{a0}{}",
            format!("{seconds:.1}").replace('.', s.decimal),
            s.seconds
        )
    } else {
        let whole = ms / 1000;
        format!("{}:{:02}", whole / 60, whole % 60)
    }
}

/// What an open card does with a tool output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputPlan {
    /// Lines the card lets the reader reach.
    pub reachable_lines: usize,
    /// Offer the action that shows the whole output.
    pub offer_full: bool,
}

/// The plan for an output of `lines` lines whose preview the engine cut as
/// `cut` says. `whole`: the card shows the whole output in its viewer,
/// every line reachable; otherwise the first [`OUTPUT_LINES`] lines are
/// drawn and anything more (lines past them, or text the engine cut) is
/// one action away.
pub fn output_plan(lines: usize, cut: Option<Truncation>, whole: bool) -> OutputPlan {
    if whole {
        return OutputPlan {
            reachable_lines: lines,
            offer_full: false,
        };
    }
    OutputPlan {
        reachable_lines: lines.min(OUTPUT_LINES),
        offer_full: cut.is_some() || lines > OUTPUT_LINES,
    }
}

/// The inset body of an open card: output in a monospaced face, at most
/// [`OUTPUT_LINES`] lines.
pub fn output_body(t: &NavakTokens, s: &FeedStrings, text: &str, error: bool) -> Div {
    let total = text.lines().count();
    let shown: String = if total > OUTPUT_LINES {
        let end = text
            .match_indices('\n')
            .nth(OUTPUT_LINES - 1)
            .map_or(text.len(), |(at, _)| at);
        text[..end].to_owned()
    } else {
        text.trim_end().to_owned()
    };
    let ink = Ink::of(t);
    // A failure's output is red on a red tint, stood in under the text of
    // its line; any other sits in its card under a hairline.
    v_flex()
        .px(px_rems(12))
        .py(px_rems(8))
        .gap(t.space.xs)
        .when(error, |body| {
            body.ml(px_rems(FAILED_INSET_PX))
                .rounded(px_rems(10))
                .bg(ink.red_fill())
        })
        .when(!error, |body| body.border_t_1().border_color(ink.line))
        .child(
            div()
                .font_family(mono_font())
                .text_size(px_f(12.))
                .line_height(px_f(18.))
                .text_color(if error { ink.red } else { ink.text2 })
                .child(shown),
        )
        .when(total > OUTPUT_LINES, |body| {
            body.child(caption(
                t,
                s.output_lines_cut
                    .replace("{shown}", &OUTPUT_LINES.to_string())
                    .replace("{total}", &crate::i18n::group_digits(total as u64)),
                t.text.tertiary,
            ))
        })
}

/// "Shortened: 16 KB of 90 KB".
pub fn cut_note(s: &FeedStrings, shown_bytes: usize, cut: Truncation) -> String {
    s.output_cut
        .replace("{shown}", &kib(s, shown_bytes as u64))
        .replace("{total}", &kib(s, cut.total_bytes))
}

/// The line that closes a turn: duration and tokens.
pub fn turn_end_text(s: &FeedStrings, summary: &TurnSummary) -> String {
    let head = match summary.outcome {
        TurnOutcome::Completed => s.turn_done,
        _ => s.turn_failed,
    };
    let seconds = summary.duration_ms as f64 / 1000.;
    let mut text = format!(
        "{head} · {}\u{a0}{}",
        format!("{seconds:.1}").replace('.', s.decimal),
        s.seconds
    );
    if let Some(usage) = summary.usage {
        let total = usage.input_tokens
            + usage.output_tokens
            + usage.cache_read_input_tokens
            + usage.cache_creation_input_tokens;
        text.push_str(&format!(
            " · {}\u{a0}{}",
            crate::i18n::group_digits(total),
            s.tokens
        ));
    }
    text
}

/// Whether the turn ended badly.
pub fn turn_failed(summary: &TurnSummary) -> bool {
    !matches!(summary.outcome, TurnOutcome::Completed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    fn numbered(lines: usize) -> String {
        (1..=lines).map(|n| format!("line {n}\n")).collect()
    }

    #[test]
    fn a_long_output_the_engine_did_not_cut_still_offers_all_of_it() {
        let plan = output_plan(numbered(1000).lines().count(), None, false);
        assert!(plan.offer_full, "1,000 lines, only {OUTPUT_LINES} drawn");
    }

    #[test]
    fn a_fetched_whole_output_reaches_its_last_line() {
        let cut = Truncation {
            total_bytes: 90_000,
            head_bytes: 12_000,
        };
        let plan = output_plan(numbered(1000).lines().count(), Some(cut), true);
        assert_eq!(plan.reachable_lines, 1000);
    }

    #[test]
    fn sizes_read_in_the_interface_language() {
        let ru = &Language::Russian.strings().feed;
        assert_eq!(kib(ru, 2048), "2,0\u{a0}КБ");
        assert_eq!(kib(ru, 90_000), "88\u{a0}КБ");
        let en = &Language::English.strings().feed;
        assert_eq!(kib(en, 1536), "1.5\u{a0}KB");
    }

    #[test]
    fn a_read_output_loses_its_line_numbers() {
        let file =
            numbered_file("    10\u{2192}fn a() {}\n    11\u{2192}\n    12\u{2192}}\n\n<note>")
                .expect("numbered");
        assert_eq!((file.first, file.last), (10, 12));
        assert_eq!(file.code, "fn a() {}\n\n}\n");
        let tabs = numbered_file("1\tone\n2\ttwo").expect("numbered");
        assert_eq!(tabs.code, "one\ntwo\n");
        assert_eq!(numbered_file("plain text"), None);
    }

    #[test]
    fn a_failed_command_names_its_exit_code() {
        assert_eq!(exit_code("Exit code 101\nerror: tests failed"), Some(101));
        assert_eq!(exit_code("error"), None);
    }

    #[test]
    fn edits_give_their_pairs_and_files_their_extension() {
        let one = serde_json::json!({ "old_string": "a", "new_string": "b" });
        assert_eq!(edit_pairs(&one), vec![("a", "b")]);
        let many = serde_json::json!({ "edits": [
            { "old_string": "a", "new_string": "b" },
            { "old_string": "c", "new_string": "d" },
        ] });
        assert_eq!(edit_pairs(&many).len(), 2);
        assert_eq!(extension("C:\\work\\src\\lib.rs"), "rs");
        assert_eq!(extension("Makefile"), "");
    }

    #[test]
    fn durations_read_in_the_interface_language() {
        let ru = &Language::Russian.strings().feed;
        assert_eq!(duration(ru, 8_400), "8,4\u{a0}с");
        assert_eq!(duration(ru, 92_000), "1:32");
    }

    #[test]
    fn a_run_reads_as_one_line_with_its_failures_apart() {
        let ru = &Language::Russian.strings().feed;
        let one = Activity {
            thoughts: 1,
            reads: 1,
            edits: 1,
            commands: 1,
            searches: 1,
            subagents: 1,
            errors: 1,
            ..Activity::default()
        };
        let (line, errors) = activity_text(ru, &one);
        assert_eq!(
            line,
            "Думал 1 раз · прочитан 1 файл · изменён 1 · 1 команда · 1 поиск · 1 субагент"
        );
        assert_eq!(errors.as_deref(), Some("1 ошибка"));
        let en = &Language::English.strings().feed;
        let (line, errors) = activity_text(en, &one);
        assert_eq!(
            line,
            "Thought once · read 1 file · edited 1 · 1 command · 1 search · 1 sub-agent"
        );
        assert_eq!(errors.as_deref(), Some("1 error"));
        // Only what happened, and the first word capitalised.
        let reads = Activity {
            reads: 2,
            ..Activity::default()
        };
        assert_eq!(
            activity_text(ru, &reads),
            ("Прочитаны 2 файла".to_owned(), None)
        );
        assert_eq!(activity_text(en, &reads).0, "Read 2 files");
    }

    #[test]
    fn a_folded_run_names_its_calls_after_their_count() {
        let ru = &Language::Russian.strings().feed;
        let item = |kind, name: &str, changed| RunItem {
            kind,
            name: name.to_owned(),
            changed,
        };
        let items = [
            item(ToolKind::Read, "client.rs", None),
            item(ToolKind::Edit, "retry.rs", Some((12, 3))),
            item(ToolKind::Search, "", None),
            item(ToolKind::Subagent, "", None),
        ];
        // Five calls, one of them failed and so not in the list.
        assert_eq!(
            run_line_text(ru, 0, 5, &items),
            (
                "5 вызовов".to_owned(),
                "прочитан client.rs, изменён retry.rs +12 \u{2212}3, поиск, субагент".to_owned()
            )
        );
        // Reasoning comes first, in lower case; past six calls, a count.
        let many: Vec<RunItem> = (0..8)
            .map(|n| item(ToolKind::Read, &format!("f{n}.rs"), None))
            .collect();
        let (lead, tail) = run_line_text(ru, 2, 8, &many);
        assert_eq!(lead, "8 вызовов");
        assert!(tail.starts_with("думал 2 раза, прочитан f0.rs"), "{tail}");
        assert!(tail.ends_with("прочитан f5.rs, ещё 2"), "{tail}");
        // Only reasoning: it leads, nothing follows.
        assert_eq!(
            run_line_text(ru, 1, 0, &[]),
            ("Думал 1 раз".to_owned(), String::new())
        );
        let en = &Language::English.strings().feed;
        assert_eq!(run_line_text(en, 0, 1, &items[..1]).0, "1 call");
        // A path leaves its folders behind; an MCP tool keeps its own name.
        let summary = ToolSummary {
            kind: ToolKind::Edit,
            subject: "C:\\work\\src\\gateway\\retry.rs".to_owned(),
            detail: Some(Detail::Changed {
                added: 1,
                removed: 0,
            }),
        };
        assert_eq!(
            RunItem::of(&summary, "Edit"),
            item(ToolKind::Edit, "retry.rs", Some((1, 0)))
        );
        let mcp = ToolSummary {
            kind: ToolKind::Mcp,
            subject: String::new(),
            detail: None,
        };
        assert_eq!(
            RunItem::of(&mcp, "mcp__github__get_issue").name,
            "get_issue"
        );
    }

    #[test]
    fn counts_in_the_run_line_agree_with_their_number() {
        let ru = &Language::Russian.strings().feed;
        let cases = [
            (1, "прочитан 1 файл"),
            (2, "прочитаны 2 файла"),
            (5, "прочитано 5 файлов"),
            (11, "прочитано 11 файлов"),
            (21, "прочитан 21 файл"),
            (24, "прочитаны 24 файла"),
        ];
        for (n, text) in cases {
            assert_eq!(ru.phrase(n, ru.run_reads), text);
        }
        assert_eq!(ru.phrase(3, ru.run_thoughts), "Думал 3 раза");
        assert_eq!(ru.phrase(5, ru.run_errors), "5 ошибок");
        let en = &Language::English.strings().feed;
        assert_eq!(en.phrase(3, en.run_thoughts), "Thought 3 times");
        assert_eq!(en.phrase(1, en.run_commands), "1 command");
        // The plain counts still read as before.
        assert_eq!(ru.count(5, ru.files), "5 файлов");
    }

    #[test]
    fn every_kind_of_work_has_a_verb() {
        let ru = &Language::Russian.strings().feed;
        assert_eq!(tool_verb(ru, ToolKind::Read, "Read"), "Прочитан");
        assert_eq!(tool_verb(ru, ToolKind::Other, "Mystery"), "Mystery");
        assert_eq!(tool_verb(ru, ToolKind::Other, ""), ru.tool_result_only);
    }
}
