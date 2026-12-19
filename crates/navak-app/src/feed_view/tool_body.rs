//! What an open tool card shows, by kind of work, above the output.
//!
//! - read a file: the lines read, with their numbers and syntax colours by
//!   the file's extension (no output below);
//! - write a file: the text written, coloured the same way;
//! - edit: the diff of the text replaced and the text put in
//!   ([`crate::diff`]), or the two texts when it is too large to compare;
//! - command: the command line, then the output;
//! - fetch: the address, then the output;
//! - another tool: its arguments as JSON, then the output;
//! - search and sub-agent: the output alone (matches as `file:line`, the
//!   sub-agent's answer).
//!
//! A failed call always shows its output, in the error colour.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::component::v_flex;
use gpui_kit::{AnyElement, App, IntoElement, ParentElement as _, SharedString, Styled as _, div};
use serde_json::Value;

use super::row::{self, HeaderExtras, caption};
use crate::code::CodeKey;
use crate::code::view::{self as code_view, Block, CodeShared};
use crate::diff::DiffInput;
use crate::diff::store::DiffShared;
use crate::feed::{EntryId, ToolCard, ToolKind, ToolSummary};
use crate::i18n::FeedStrings;
use crate::theme::{NavakTokens, TextRoleStyle as _, mono_font, px_rems};

fn text<'a>(input: Option<&'a Value>, field: &str) -> Option<&'a str> {
    input?.get(field)?.as_str()
}

pub(super) fn path<'a>(tool: &ToolCard<'a>) -> Option<&'a str> {
    tool.canonical
        .and_then(|c| c.file_path.as_deref())
        .or_else(|| text(tool.input, "file_path"))
        .or_else(|| text(tool.input, "notebook_path"))
}

/// The output of a successful call that the engine did not cut.
fn whole_result<'a>(tool: &ToolCard<'a>) -> Option<&'a str> {
    let result = tool.result.as_ref()?;
    (!result.is_error && result.truncated.is_none()).then_some(result.content)
}

/// The lines a `Read` card shows.
#[derive(Debug)]
pub struct ReadFile {
    /// Number of the first line.
    pub first: usize,
    /// Number of the last line.
    pub last: usize,
    /// The lines without their numbers.
    pub code: SharedString,
}

/// What the `Read` cards near the screen got from their results, per row
/// revision: a card drawn again does not decode its result again, and a
/// closed one only reads its line range.
#[derive(Debug, Default)]
pub struct ReadCache {
    cards: HashMap<EntryId, ReadEntry>,
    scans: u64,
    builds: u64,
}

#[derive(Debug)]
struct ReadEntry {
    revision: u32,
    range: Option<(usize, usize)>,
    file: Option<Arc<ReadFile>>,
}

impl ReadCache {
    fn entry(&mut self, entry: EntryId, revision: u32, tool: &ToolCard<'_>) -> &mut ReadEntry {
        let scans = &mut self.scans;
        let held = self.cards.entry(entry).or_insert(ReadEntry {
            revision: revision.wrapping_add(1),
            range: None,
            file: None,
        });
        if held.revision != revision {
            *scans += 1;
            *held = ReadEntry {
                revision,
                range: whole_result(tool).and_then(row::numbered_range),
                file: None,
            };
        }
        held
    }

    /// The line range of `tool`'s result, if it is a whole numbered file.
    pub fn range(
        &mut self,
        entry: EntryId,
        revision: u32,
        tool: &ToolCard<'_>,
    ) -> Option<(usize, usize)> {
        self.entry(entry, revision, tool).range
    }

    /// The lines of `tool`'s result, if it is a whole numbered file.
    pub fn file(
        &mut self,
        entry: EntryId,
        revision: u32,
        tool: &ToolCard<'_>,
    ) -> Option<Arc<ReadFile>> {
        let held = self.entry(entry, revision, tool);
        held.range?;
        if held.file.is_none() {
            let file = whole_result(tool).and_then(row::numbered_file)?;
            held.file = Some(Arc::new(ReadFile {
                first: file.first,
                last: file.last,
                code: file.code.into(),
            }));
            self.builds += 1;
        }
        self.cards.get(&entry).and_then(|held| held.file.clone())
    }

    /// Keeps the cards of the rows `keep` says yes to.
    pub fn retain(&mut self, mut keep: impl FnMut(EntryId) -> bool) {
        self.cards.retain(|&entry, _| keep(entry));
    }

    /// Drops everything: another session.
    pub fn clear(&mut self) {
        self.cards.clear();
    }

    /// Cards held.
    pub fn len(&self) -> usize {
        self.cards.len()
    }

    /// Whether no card is held.
    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// Results scanned for their range, for tests and measurements.
    pub fn scans(&self) -> u64 {
        self.scans
    }

    /// Results turned into code, for tests and measurements.
    pub fn builds(&self) -> u64 {
        self.builds
    }
}

/// The facts a header shows for `tool` beyond its summary.
///
/// `read` is the line range of a `Read` that returned a whole file
/// ([`ReadCache::range`]).
pub fn header_extras(
    s: &FeedStrings,
    summary: &ToolSummary,
    tool: &ToolCard<'_>,
    read: Option<(usize, usize)>,
) -> HeaderExtras {
    let mut extras = HeaderExtras::default();
    match summary.kind {
        ToolKind::Read | ToolKind::Edit | ToolKind::Write => {
            extras.subject = path(tool).map(|p| p.trim().to_owned());
            if summary.kind == ToolKind::Read
                && let Some((first, last)) = read
            {
                extras.facts.push(
                    s.read_range
                        .replace("{from}", &first.to_string())
                        .replace("{to}", &last.to_string()),
                );
            }
            if summary.kind == ToolKind::Edit
                && let Some(input) = tool.input
            {
                let hunks = row::edit_pairs(input).len();
                if hunks > 1 {
                    extras.facts.push(s.count(hunks as u64, s.hunks));
                }
            }
        }
        ToolKind::Command => {
            if let Some(code) = tool
                .result
                .as_ref()
                .filter(|r| r.is_error)
                .and_then(|r| row::exit_code(r.content))
            {
                extras
                    .facts
                    .push(s.exit_code.replace("{code}", &code.to_string()));
            }
        }
        _ => {}
    }
    if let Some(ms) = tool.duration_ms {
        extras.facts.push(row::duration(s, ms));
    }
    extras
}

/// Whether the open card shows the call's output under its body; `read`
/// as for [`header_extras`].
pub fn shows_output(
    summary: &ToolSummary,
    tool: &ToolCard<'_>,
    read: Option<(usize, usize)>,
) -> bool {
    let Some(result) = &tool.result else {
        return true;
    };
    if result.is_error {
        return true;
    }
    match summary.kind {
        ToolKind::Read => read.is_none(),
        ToolKind::Write | ToolKind::Edit => false,
        _ => true,
    }
}

/// The body of an open card above its output, if its kind has one; `read`
/// is the file a `Read` returned ([`ReadCache::file`]); an edit's diff is
/// kept per `revision` of its row.
#[allow(clippy::too_many_arguments)]
pub fn body(
    t: &NavakTokens,
    s: &'static FeedStrings,
    code: &CodeShared,
    diffs: &DiffShared,
    entry: EntryId,
    revision: u32,
    summary: &ToolSummary,
    tool: &ToolCard<'_>,
    read: Option<Arc<ReadFile>>,
    cx: &mut App,
) -> Option<AnyElement> {
    let key = CodeKey { entry, at: 0 };
    let inset = |content: AnyElement| {
        let ink = super::ink::Ink::of(t);
        div()
            .px(px_rems(12))
            .py(px_rems(8))
            .bg(ink.well)
            .border_t_1()
            .border_color(ink.line)
            .child(content)
            .into_any_element()
    };
    let mono = |text: String, color| {
        div()
            .text_role(t.font.code)
            .font_family(mono_font())
            .text_color(color)
            .child(text)
            .into_any_element()
    };
    match summary.kind {
        ToolKind::Read => {
            let file = read?;
            let lang = row::extension(path(tool).unwrap_or_default()).to_owned();
            Some(flush(
                t,
                code_view::render(
                    t,
                    s,
                    code,
                    Block {
                        key,
                        lang: lang.into(),
                        label: None,
                        code: file.code.clone(),
                        closed: true,
                        first_line: Some(file.first),
                        header: false,
                    },
                    cx,
                ),
            ))
        }
        ToolKind::Write => {
            let content = text(tool.input, "content")?;
            let lang = row::extension(path(tool).unwrap_or_default()).to_owned();
            Some(flush(
                t,
                code_view::render(
                    t,
                    s,
                    code,
                    Block {
                        key,
                        lang: lang.into(),
                        label: None,
                        code: content.to_owned().into(),
                        closed: true,
                        first_line: Some(1),
                        header: false,
                    },
                    cx,
                ),
            ))
        }
        ToolKind::Edit => {
            let input = tool.input?;
            let lang = row::extension(path(tool).unwrap_or_default());
            let result = tool.result.as_ref().map(|r| r.content);
            crate::diff::view::body(
                t,
                s,
                diffs,
                code,
                entry,
                revision,
                lang,
                || DiffInput::from_edit(input, result),
                cx,
            )
        }
        ToolKind::Command => {
            let command = text(tool.input, "command")?;
            Some(inset(mono(
                format!("$ {}", command.trim()),
                t.text.secondary,
            )))
        }
        ToolKind::Fetch => {
            let url = text(tool.input, "url")?;
            Some(inset(mono(url.to_owned(), t.text.secondary)))
        }
        ToolKind::Mcp | ToolKind::Other | ToolKind::Todo => {
            let input = tool
                .input
                .filter(|i| i.as_object().is_some_and(|o| !o.is_empty()))?;
            let json = serde_json::to_string_pretty(input).ok()?;
            Some(inset(
                v_flex()
                    .gap(t.space.xxs)
                    .child(caption(t, s.tool_arguments, t.text.tertiary))
                    .child(mono(json, t.text.secondary))
                    .into_any_element(),
            ))
        }
        ToolKind::Search | ToolKind::Subagent => None,
    }
}

/// A code view inside a card: its own frame becomes the card's inset.
fn flush(t: &NavakTokens, block: AnyElement) -> AnyElement {
    div()
        .p(t.space.xs)
        .bg(t.card.inset)
        .border_t_1()
        .border_color(t.card.border)
        .child(block)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::feed::ToolOutcome;
    use crate::i18n::Language;

    fn card<'a>(name: &'a str, input: &'a Value, result: Option<ToolOutcome<'a>>) -> ToolCard<'a> {
        ToolCard {
            id: "t1",
            name: Some(name),
            kind: None,
            canonical: None,
            input: Some(input),
            partial_input: None,
            result,
            sub_steps: 0,
            streaming: false,
            duration_ms: Some(8_400),
        }
    }

    fn ok(content: &str) -> ToolOutcome<'_> {
        ToolOutcome {
            content,
            is_error: false,
            truncated: None,
            images: &[],
        }
    }

    /// The header line of every kind of tool, in both languages.
    #[test]
    fn every_kind_of_card_says_what_it_did() {
        let read = json!({ "file_path": "C:\\work\\demo\\src\\lib.rs" });
        let edit = json!({ "file_path": "src/a.rs", "old_string": "a\n", "new_string": "b\nc\n" });
        let bash = json!({ "command": "cargo test", "description": "Run the tests" });
        let grep = json!({ "pattern": "fn main" });
        let task = json!({ "description": "Ревью диффа" });
        let fetch = json!({ "url": "https://example.com/a" });
        let mcp = json!({ "query": "status" });
        let mut failed = ok("Exit code 101\nerror");
        failed.is_error = true;
        let cases: Vec<(ToolCard<'_>, [&str; 2])> = vec![
            (
                card(
                    "Read",
                    &read,
                    Some(ok("    10\u{2192}a\n    11\u{2192}b\n")),
                ),
                [
                    "Прочитан · C:\\work\\demo\\src\\lib.rs · строки 10–11 · 8,4\u{a0}с · 2 строки",
                    "Read · C:\\work\\demo\\src\\lib.rs · lines 10–11 · 8.4\u{a0}s · 2 lines",
                ],
            ),
            (
                card("Edit", &edit, Some(ok("ok"))),
                [
                    "Изменён · src/a.rs · 8,4\u{a0}с · +2 −1",
                    "Edited · src/a.rs · 8.4\u{a0}s · +2 −1",
                ],
            ),
            (
                card("Bash", &bash, Some(failed.clone())),
                [
                    "Запущено · Run the tests · код выхода 101 · 8,4\u{a0}с",
                    "Ran · Run the tests · exit code 101 · 8.4\u{a0}s",
                ],
            ),
            (
                card("Grep", &grep, Some(ok("Found 3 files\na\nb\nc"))),
                [
                    "Поиск · fn main · 8,4\u{a0}с · 3 совпадения",
                    "Searched · fn main · 8.4\u{a0}s · 3 matches",
                ],
            ),
            (
                card("Task", &task, Some(ok("done"))),
                [
                    "Субагент · Ревью диффа · 8,4\u{a0}с",
                    "Sub-agent · Ревью диффа · 8.4\u{a0}s",
                ],
            ),
            (
                card("WebFetch", &fetch, Some(ok("page"))),
                [
                    "Загружено · example.com · 8,4\u{a0}с",
                    "Fetched · example.com · 8.4\u{a0}s",
                ],
            ),
            (
                card("mcp__demo__lookup", &mcp, Some(ok("x"))),
                ["MCP · status · 8,4\u{a0}с", "MCP · status · 8.4\u{a0}s"],
            ),
        ];
        for (tool, expected) in cases {
            for (language, expected) in [Language::Russian, Language::English]
                .into_iter()
                .zip(expected)
            {
                let s = &language.strings().feed;
                assert_eq!(line(s, &tool), expected, "{language:?}");
            }
        }
    }

    /// The header as one line of text: verb, subject, facts, number.
    fn line(s: &FeedStrings, tool: &ToolCard<'_>) -> String {
        let summary = tool.summary();
        let read = whole_result(tool).and_then(row::numbered_range);
        let extras = header_extras(s, &summary, tool, read);
        let mut parts = vec![
            row::tool_verb(s, summary.kind, tool.name.unwrap_or_default()).to_owned(),
            extras.subject.unwrap_or(summary.subject.clone()),
        ];
        parts.extend(extras.facts);
        if !tool.is_error()
            && let Some(detail) = summary.detail
        {
            parts.push(row::detail_text(s, detail));
        }
        parts.join(" · ")
    }

    #[test]
    fn a_read_card_decodes_its_result_once_and_a_closed_one_builds_no_code() {
        let read = json!({ "file_path": "a.rs" });
        let output: String = (1..=2000)
            .map(|n| format!("{n:>6}\u{2192}let x = {n};\n"))
            .collect();
        let tool = card("Read", &read, Some(ok(&output)));
        let mut cache = ReadCache::default();
        let entry = EntryId(7);
        // Frames of the closed card: its header and its output check.
        for _ in 0..3 {
            assert_eq!(cache.range(entry, 1, &tool), Some((1, 2000)));
            assert_eq!(cache.range(entry, 1, &tool), Some((1, 2000)));
        }
        assert_eq!(cache.builds(), 0, "a closed card builds no code");
        assert!(cache.scans() <= 1, "{} scans", cache.scans());
        // Frames of the open card.
        for _ in 0..3 {
            cache.range(entry, 1, &tool);
            let file = cache.file(entry, 1, &tool);
            assert!(file.is_some_and(|file| file.code.starts_with("let x = 1;\n")));
        }
        assert_eq!(cache.builds(), 1);
        assert!(cache.scans() <= 1);
        // The row changed: its result is read again.
        cache.file(entry, 2, &tool);
        assert_eq!(cache.builds(), 2);
    }

    #[test]
    fn a_read_shows_its_code_and_a_failure_its_output() {
        let input = json!({ "file_path": "a.rs" });
        let tool = card("Read", &input, Some(ok("1\tfn a() {}\n")));
        let read = whole_result(&tool).and_then(row::numbered_range);
        assert!(!shows_output(&tool.summary(), &tool, read));
        let mut failed = ok("File does not exist.");
        failed.is_error = true;
        let tool = card("Read", &input, Some(failed));
        let read = whole_result(&tool).and_then(row::numbered_range);
        assert!(shows_output(&tool.summary(), &tool, read));
    }
}
