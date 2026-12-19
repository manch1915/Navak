//! One note in the Basic Memory format.

use std::path::PathBuf;
use std::time::SystemTime;

use crate::frontmatter::{self, FrontMatter};
use crate::text::TextDoc;

/// A fact in a note: `- [category] text #tag (context)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    /// The category in brackets.
    pub category: String,
    /// The text, without the trailing context.
    pub content: String,
    /// `#tags` in the text, without `#`.
    pub tags: Vec<String>,
    /// The text in parentheses at the end, if any.
    pub context: Option<String>,
}

/// A link from a note to another: `- relation_type [[Target]] (context)`, or a bare
/// `[[Target]]` anywhere else in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    /// The relation type; `links_to` for a bare wikilink.
    pub kind: String,
    /// The target's title or permalink, as written (an `|alias` is dropped).
    pub target: String,
    /// The text in parentheses at the end, if any.
    pub context: Option<String>,
}

/// The relation type of a bare `[[wikilink]]`.
pub const LINKS_TO: &str = "links_to";

/// A note read from the notes folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// Path from the notes folder with `/` between names, such as `projects/navak.md`.
    pub rel_path: String,
    /// The title: the `title` field, else the first `# ` heading, else the file name.
    pub title: String,
    /// The `type` field.
    pub note_type: Option<String>,
    /// The `permalink` field (the Basic Memory indexer adds it on its own).
    pub permalink: Option<String>,
    /// Tags from the `tags` field, then `#tags` of observations; no repeats.
    pub tags: Vec<String>,
    /// Observations in order.
    pub observations: Vec<Observation>,
    /// Relations, then bare wikilinks, in order.
    pub relations: Vec<Relation>,
    /// The front matter, with every field kept.
    pub front: Option<FrontMatter>,
    /// When the file was last changed.
    pub modified: Option<SystemTime>,
    /// The file as read: text, storage and fingerprint.
    pub doc: TextDoc,
    body_start: usize,
}

impl Note {
    /// Reads a note from its text.
    pub(crate) fn parse(rel_path: String, doc: TextDoc, modified: Option<SystemTime>) -> Self {
        let (front, body_start) = match frontmatter::locate(&doc.text) {
            Some(found) => (Some(found.front), found.body_start),
            None => (None, 0),
        };
        let body = &doc.text[body_start..];
        let field = |key: &str| {
            front
                .as_ref()
                .and_then(|f| f.get(key))
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .filter(|s| !s.trim().is_empty())
        };
        let stem = rel_path
            .rsplit('/')
            .next()
            .unwrap_or(&rel_path)
            .trim_end_matches(".md")
            .trim_end_matches(".MD")
            .to_owned();
        let title = field("title")
            .or_else(|| first_heading(body))
            .unwrap_or(stem);
        let front_tags = front
            .as_ref()
            .and_then(|f| f.get("tags"))
            .map(|v| v.as_list())
            .unwrap_or_default();
        let header = front_tags
            .iter()
            .flat_map(|s| s.split_whitespace())
            .map(|s| s.trim_start_matches('#'))
            .filter(|s| !s.is_empty());
        let (observations, relations) = parse_body(body);
        // Size the set from parsed observation tags. Hashes in prose and fenced code
        // do not reserve space, and no temporary list of tag occurrences is needed.
        let count = observations.iter().map(|o| o.tags.len()).sum::<usize>();
        let words = observations
            .iter()
            .flat_map(|o| o.tags.iter().map(String::as_str));
        let tags = unique_tags(header.chain(words), count);
        Self {
            note_type: field("type"),
            permalink: field("permalink"),
            rel_path,
            title,
            tags,
            observations,
            relations,
            front,
            modified,
            doc,
            body_start,
        }
    }

    /// The text after the front matter.
    pub fn body(&self) -> &str {
        &self.doc.text[self.body_start..]
    }

    /// The full path of the file.
    pub fn path(&self) -> &PathBuf {
        &self.doc.path
    }

    /// The text an index should hold for the note: the title, the tags and the body.
    pub fn index_text(&self) -> String {
        let mut out = String::with_capacity(self.title.len() + self.body().len() + 64);
        out.push_str(&self.title);
        out.push('\n');
        out.push_str(&self.tags.join(" "));
        out.push('\n');
        out.push_str(self.body());
        out
    }
}

/// While keys stay sorted, only the preceding key can repeat. Imported lists
/// may be alphabetical, or group keys by length and sort within each group.
/// After the first inversion in both orders, index the prefix and continue
/// with the ordinary randomized set. The output always keeps encounter order.
fn unique_tags<'a>(mut words: impl Iterator<Item = &'a str> + Clone, count: usize) -> Vec<String> {
    let start = words.clone();
    let mut tags = Vec::new();
    let Some(mut previous) = words.next() else {
        return tags;
    };
    tags.push(previous.to_owned());
    let mut prefix = 1;
    let (mut lexical, mut by_length) = (true, true);
    while let Some(word) = words.next() {
        let order = previous.cmp(word);
        lexical &= !order.is_gt();
        by_length &= previous.len() < word.len() || previous.len() == word.len() && !order.is_gt();
        if !lexical && !by_length {
            let mut seen = std::collections::HashSet::with_capacity(count);
            seen.extend(start.take(prefix));
            tags.extend(
                std::iter::once(word)
                    .chain(words)
                    .filter(|word| seen.insert(*word))
                    .map(str::to_owned),
            );
            break;
        }
        if !order.is_eq() {
            tags.push(word.to_owned());
        }
        previous = word;
        prefix += 1;
    }
    tags
}

fn first_heading(body: &str) -> Option<String> {
    let mut in_code = false;
    for line in body.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if !in_code && let Some(h) = t.strip_prefix("# ") {
            let h = h.trim();
            if !h.is_empty() {
                return Some(h.to_owned());
            }
        }
    }
    None
}

/// Observations, relations and bare wikilinks of a note's body, outside code blocks.
fn parse_body(body: &str) -> (Vec<Observation>, Vec<Relation>) {
    let mut observations = Vec::new();
    let mut relations = Vec::new();
    let mut links = Vec::new();
    let has_wikilinks = body.contains("[[");
    // Unicode whitespace also includes the ASCII vertical tab, which trim_ascii
    // and split_ascii_whitespace leave alone.
    let ascii_words = body.is_ascii() && !body.as_bytes().contains(&0x0b);
    let mut in_code = false;
    for line in body.split_terminator('\n') {
        let t = if ascii_words {
            line.trim_ascii_start()
        } else {
            line.trim_start()
        };
        match t.as_bytes() {
            [b'`', b'`', b'`', ..] | [b'~', b'~', b'~', ..] => {
                in_code = !in_code;
                continue;
            }
            _ if in_code => continue,
            [b'-' | b'*', b' ', ..] => {
                let item = &t[2..];
                if let Some(obs) = observation(item, ascii_words) {
                    observations.push(obs);
                } else if has_wikilinks && let Some(rel) = relation(item) {
                    relations.push(rel);
                    continue;
                }
            }
            _ => {}
        }
        if has_wikilinks {
            collect_wikilinks(t, &mut links);
        }
    }
    relations.extend(links.into_iter().map(|target| Relation {
        kind: LINKS_TO.to_owned(),
        target,
        context: None,
    }));
    (observations, relations)
}

fn trim_space(text: &str, ascii_words: bool) -> &str {
    if ascii_words {
        text.trim_ascii()
    } else {
        text.trim()
    }
}

/// `[category] text #tag (context)`; task boxes (`[ ]`, `[x]`) are not observations.
fn observation(item: &str, ascii_words: bool) -> Option<Observation> {
    let rest = item.strip_prefix('[')?;
    let close = rest.find(']')?;
    let category = trim_space(&rest[..close], ascii_words);
    if category.is_empty() || category.eq_ignore_ascii_case("x") || rest[..close].starts_with('[') {
        return None;
    }
    let text = trim_space(&rest[close + 1..], ascii_words);
    if text.is_empty() {
        return None;
    }
    let (content, context) = split_context(text);
    let tags = observation_tags(content, ascii_words);
    Some(Observation {
        category: category.to_owned(),
        content: content.to_owned(),
        tags,
        context,
    })
}

fn observation_tags(content: &str, ascii_words: bool) -> Vec<String> {
    let bytes = content.as_bytes();
    let mut tags = Vec::new();
    let mut at = 0;
    while let Some(offset) = content[at..].find('#') {
        let hash = at + offset;
        at = hash + 1;
        if hash != 0 {
            let previous = bytes[hash - 1];
            let boundary = if previous.is_ascii() {
                previous.is_ascii_whitespace() || previous == 0x0b
            } else {
                content[..hash].ends_with(char::is_whitespace)
            };
            if !boundary {
                continue;
            }
        }
        let tail = &content[at..];
        let end = if ascii_words {
            tail.as_bytes().iter().position(u8::is_ascii_whitespace)
        } else {
            tail.find(char::is_whitespace)
        };
        let word = &tail[..end.unwrap_or(tail.len())];
        at += word.len();
        let tag = match word.as_bytes().last() {
            Some(last) if last.is_ascii_alphanumeric() || matches!(last, b'-' | b'_') => word,
            _ => word.trim_end_matches(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')),
        };
        if !tag.is_empty() {
            if tags.is_empty() {
                tags.reserve_exact(1);
            }
            tags.push(tag.to_owned());
        }
    }
    tags
}

/// `type [[Target]] (context)` or `"type with spaces" [[Target]]`.
fn relation(item: &str) -> Option<Relation> {
    let open = item.find("[[")?;
    let kind = item[..open].trim();
    if kind.is_empty() {
        return None;
    }
    let kind = kind
        .strip_prefix('"')
        .and_then(|k| k.strip_suffix('"'))
        .unwrap_or(kind);
    if kind.contains("[[") {
        return None;
    }
    let after = &item[open + 2..];
    let close = after.find("]]")?;
    let target = link_target(&after[..close])?;
    let rest = after[close + 2..].trim();
    let context = rest
        .strip_prefix('(')
        .and_then(|r| r.strip_suffix(')'))
        .map(|c| c.trim().to_owned());
    if !rest.is_empty() && context.is_none() {
        return None;
    }
    Some(Relation {
        kind: kind.to_owned(),
        target,
        context,
    })
}

fn link_target(inner: &str) -> Option<String> {
    let target = inner.split('|').next().unwrap_or(inner).trim();
    (!target.is_empty()).then(|| target.to_owned())
}

/// Every `[[target]]` in a line, outside code spans.
///
/// One pass over the line: every byte is looked at a bounded number of times.
fn collect_wikilinks(line: &str, out: &mut Vec<String>) {
    let bytes = line.as_bytes();
    let mut in_span = false;
    let mut i = 0;
    // The next `]]` and the next backtick at or after some point, found once and reused
    // while the scan has not passed them.
    let mut close_at = Next::default();
    let mut tick_at = Next::default();
    while i < bytes.len() {
        match bytes[i] {
            b'`' => {
                in_span = !in_span;
                i += 1;
            }
            b'[' if !in_span && bytes.get(i + 1) == Some(&b'[') => {
                // Without a `]]` further on, no later `[[` can close either.
                let Some(close) = close_at.find(line, i + 2, "]]") else {
                    break;
                };
                match tick_at.find(line, i + 2, "`") {
                    // A code span starts inside: go on from its backtick.
                    Some(tick) if tick < close => i = tick,
                    _ => {
                        out.extend(link_target(&line[i + 2..close]));
                        i = close + 2;
                    }
                }
            }
            _ => i += 1,
        }
    }
}

/// The position of the next occurrence of a pattern, remembered between calls.
#[derive(Default)]
struct Next {
    /// `Some(None)`: no occurrence at or after `from`.
    found: Option<Option<usize>>,
    from: usize,
}

impl Next {
    /// The first occurrence of `pat` at or after `from`; calls with growing `from` scan
    /// each byte once.
    fn find(&mut self, hay: &str, from: usize, pat: &str) -> Option<usize> {
        if let Some(found) = self.found
            && from >= self.from
            && found.is_none_or(|at| at >= from)
        {
            return found;
        }
        let found = hay[from..].find(pat).map(|p| from + p);
        self.found = Some(found);
        self.from = from;
        found
    }
}

/// Splits a trailing `(context)` off.
fn split_context(text: &str) -> (&str, Option<String>) {
    if text.ends_with(')')
        && let Some(open) = text.rfind(" (")
    {
        let context = text[open + 2..text.len() - 1].trim();
        return (text[..open].trim_end(), Some(context.to_owned()));
    }
    (text, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{Fingerprint, LineEnding};

    fn note(text: &str) -> Note {
        let doc = TextDoc {
            path: PathBuf::from("n.md"),
            text: text.to_owned(),
            line_ending: LineEnding::Lf,
            bom: false,
            fingerprint: Fingerprint::of(text.as_bytes()),
            masked: false,
        };
        Note::parse("folder/n.md".into(), doc, None)
    }

    #[test]
    fn reads_the_basic_memory_format() {
        let n = note(
            "---\ntitle: Caddy setup\ntype: note\npermalink: infra/caddy-setup\ntags:\n- infra\n---\n\n# Caddy setup\n\n## Observations\n- [fact] Reload with `caddy reload` #caddy #ops (checked in December)\n- [ ] a task, not an observation\n\n## Relations\n- relates_to [[VPS]]\n- \"part of\" [[Infra|infrastructure]] (since 2025)\n\nSee also [[Docker]] and `[[not a link]]`.\n```\n- [code] not this\n```\n",
        );
        assert_eq!(n.title, "Caddy setup");
        assert_eq!(n.note_type.as_deref(), Some("note"));
        assert_eq!(n.permalink.as_deref(), Some("infra/caddy-setup"));
        assert_eq!(n.tags, vec!["infra", "caddy", "ops"]);
        assert_eq!(
            n.observations,
            vec![Observation {
                category: "fact".into(),
                content: "Reload with `caddy reload` #caddy #ops".into(),
                tags: vec!["caddy".into(), "ops".into()],
                context: Some("checked in December".into()),
            }]
        );
        let rels: Vec<(&str, &str)> = n
            .relations
            .iter()
            .map(|r| (r.kind.as_str(), r.target.as_str()))
            .collect();
        assert_eq!(
            rels,
            vec![
                ("relates_to", "VPS"),
                ("part of", "Infra"),
                ("links_to", "Docker")
            ]
        );
        assert_eq!(n.relations[1].context.as_deref(), Some("since 2025"));
    }

    #[test]
    fn note_tags_keep_the_first_spelling_and_observation_tags_keep_repeats() {
        let n = note(
            "---\ntags: ['##Мир Мир', 'мир\u{2003}окно']\n---\n- [факт] #окно #ёж,\u{2003}#ёж #Мир\n",
        );
        assert_eq!(n.tags, ["Мир", "мир", "окно", "ёж"]);
        assert_eq!(n.observations[0].tags, ["окно", "ёж", "ёж", "Мир"]);
    }

    #[test]
    fn vertical_tabs_are_word_boundaries_in_an_ascii_note() {
        let n = note("- [fact] #one\x0b#two\n");
        assert_eq!(n.tags, ["one", "two"]);
    }

    #[test]
    fn ordered_prefixes_and_late_repeats_keep_the_first_occurrence() {
        for words in [
            &["a", "alpha", "alpha", "b", "beta", "ёж"][..],
            &["v", "z", "ka", "ka", "abc", "ёлка"][..],
            &["q", "q", "aa", "bb", "bb", "q", "a", "aa", "Ё", "ё", "Ё"][..],
        ] {
            let mut expected = Vec::new();
            for &word in words {
                if !expected.contains(&word) {
                    expected.push(word);
                }
            }
            assert_eq!(unique_tags(words.iter().copied(), words.len()), expected);
        }
    }

    #[test]
    fn only_a_hash_at_a_word_boundary_starts_a_tag() {
        let n = note(
            "- [факт] word#mid проба#нет ##начало #in#side… #tag- #два,\u{a0}#_ #. (#context)\n",
        );
        assert_eq!(
            n.observations[0].tags,
            ["#начало", "in#side", "tag-", "два", "_"]
        );
        assert_eq!(n.observations[0].context.as_deref(), Some("#context"));
    }

    #[test]
    fn title_falls_back_to_heading_then_file_name() {
        assert_eq!(note("# Заголовок\ntext").title, "Заголовок");
        assert_eq!(note("no heading").title, "n");
    }
}
