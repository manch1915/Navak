//! YAML front matter between `---` lines, read and edited without a full YAML parser.
//!
//! Notes carry fields this crate does not know: ones the owner added, and `permalink` that
//! the Basic Memory indexer writes on its own. Parsing the block into a map and writing the
//! map back would reorder, requote or drop them. Instead the block is kept as lines: each
//! top-level key (plain, `"double"` or `'single'` quoted) owns its line and the indented,
//! `- `, blank and comment lines under it. Reading understands plain and quoted scalars and
//! lists; anything else is kept as raw text.
//!
//! Editing replaces only the lines of the field that changes. A line that is neither a key
//! nor part of one (a flow mapping such as `{"title": "A"}`, a stray `[a, b]`) is never
//! touched; while such a line exists, adding or removing a field is refused, because the
//! field might be hidden inside it. A key written twice is refused too. A refused edit is
//! [`Error::Invalid`] and changes nothing.

use std::ops::Range;

use crate::{Error, TextFilter};

/// The value of a front matter field, as far as this crate understands it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// No value (`key:` with nothing under it).
    Null,
    /// A plain or quoted scalar.
    Str(String),
    /// A list, inline (`[a, b]`) or as `- item` lines.
    List(Vec<String>),
    /// Anything else (a map, a block scalar): the raw text after the key.
    Other(String),
}

impl Value {
    /// The value as a list of strings: a list as is, a scalar split at commas.
    pub fn as_list(&self) -> Vec<String> {
        match self {
            Self::List(items) => items.clone(),
            Self::Str(s) => s
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            Self::Null | Self::Other(_) => Vec::new(),
        }
    }

    /// The value as one string, if it is a scalar.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// One top-level field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// The key, unquoted.
    pub key: String,
    /// The value as understood.
    pub value: Value,
    /// The key as written, quotes included.
    key_raw: String,
    /// The field's lines in [`FrontMatter::lines`].
    lines: Range<usize>,
}

/// A front matter block, kept line by line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontMatter {
    /// The lines between the fences, without line ends.
    lines: Vec<String>,
    /// The top-level fields; lines before the first key belong to none.
    fields: Vec<Field>,
    /// Whether some line is neither a key nor part of a field.
    opaque: bool,
    /// The closing fence as written (`---` or `...`).
    close: String,
}

/// Where the front matter is in a text.
pub(crate) struct Located {
    pub(crate) front: FrontMatter,
    /// Byte offset of the first byte after the closing fence line.
    pub(crate) body_start: usize,
}

/// Finds and reads front matter at the very start of `text` (lines end in `\n`).
pub(crate) fn locate(text: &str) -> Option<Located> {
    let mut offset = 0;
    let mut lines = text.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end() != "---" {
        return None;
    }
    offset += first.len();
    let mut inner = Vec::new();
    for line in lines {
        offset += line.len();
        let bare = line.trim_end_matches(['\n', '\r']);
        if bare.trim_end() == "---" || bare.trim_end() == "..." {
            let close = bare.trim_end().to_owned();
            return Some(Located {
                front: FrontMatter::from_lines(inner, close),
                body_start: offset,
            });
        }
        inner.push(bare.to_owned());
    }
    None
}

const UNREADABLE: &str =
    "the front matter has lines that cannot be read, and the field may be among them";
const TWICE: &str = "the front matter has the field more than once";
const UNMASKABLE: &str = "a secret in the front matter cannot be masked without breaking it";

impl FrontMatter {
    /// An empty block.
    pub fn new() -> Self {
        Self {
            lines: Vec::new(),
            fields: Vec::new(),
            opaque: false,
            close: "---".to_owned(),
        }
    }

    fn from_lines(lines: Vec<String>, close: String) -> Self {
        let mut fm = Self {
            lines,
            fields: Vec::new(),
            opaque: false,
            close,
        };
        fm.reparse();
        fm
    }

    fn reparse(&mut self) {
        let mut fields: Vec<Field> = Vec::new();
        let mut opaque = false;
        let mut current = false;
        for (i, line) in self.lines.iter().enumerate() {
            if let Some(key) = parse_key(line) {
                fields.push(Field {
                    key: key.key,
                    value: Value::Null,
                    key_raw: line[..key.raw_len].to_owned(),
                    lines: i..i + 1,
                });
                current = true;
            } else if is_continuation(line) {
                if current && let Some(last) = fields.last_mut() {
                    last.lines.end = i + 1;
                }
            } else {
                opaque = true;
                current = false;
            }
        }
        for field in &mut fields {
            let lines = &self.lines[field.lines.clone()];
            let inline = lines
                .first()
                .and_then(|l| l.get(field.key_raw.len()..))
                .map(|rest| rest.trim_start().strip_prefix(':').unwrap_or(rest))
                .unwrap_or("");
            field.value = parse_value(inline, &lines[1..]);
        }
        self.fields = fields;
        self.opaque = opaque;
    }

    /// The fields in order.
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    /// The value of `key`, if present.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.fields.iter().find(|f| f.key == key).map(|f| &f.value)
    }

    /// The index of the one field named `key`; `None` if there is none and that is
    /// certain.
    fn find_unique(&self, key: &str) -> Result<Option<usize>, Error> {
        let mut found = self
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| f.key == key)
            .map(|(i, _)| i);
        match (found.next(), found.next()) {
            (Some(_), Some(_)) => Err(Error::Invalid(TWICE)),
            (Some(i), None) => Ok(Some(i)),
            (None, _) if self.opaque => Err(Error::Invalid(UNREADABLE)),
            (None, _) => Ok(None),
        }
    }

    /// Sets `key` to a scalar, replacing only that field's lines (or appending it).
    pub fn set_str(&mut self, key: &str, value: &str) -> Result<(), Error> {
        let index = self.find_unique(key)?;
        let key_text = self.key_text(index, key);
        self.replace(index, vec![format!("{key_text}: {}", quote(value))]);
        Ok(())
    }

    /// Sets `key` to a list of `- item` lines, replacing only that field's lines (or
    /// appending it).
    pub fn set_list(&mut self, key: &str, items: &[String]) -> Result<(), Error> {
        let index = self.find_unique(key)?;
        let key_text = self.key_text(index, key);
        let mut lines = vec![format!("{key_text}:")];
        lines.extend(items.iter().map(|item| format!("- {}", quote(item))));
        self.replace(index, lines);
        Ok(())
    }

    /// Removes `key` and its lines.
    pub fn remove(&mut self, key: &str) -> Result<(), Error> {
        if let Some(index) = self.find_unique(key)? {
            let range = self.own_lines(index);
            self.lines.drain(range);
            self.reparse();
        }
        Ok(())
    }

    fn key_text(&self, index: Option<usize>, key: &str) -> String {
        match index {
            Some(i) => self.fields[i].key_raw.clone(),
            None => quote(key),
        }
    }

    /// A field's lines without the blank and comment lines at its end, which belong to
    /// what follows.
    fn own_lines(&self, index: usize) -> Range<usize> {
        let field = &self.fields[index];
        let mut end = field.lines.end;
        while end > field.lines.start + 1 && is_trailing_filler(&self.lines[end - 1]) {
            end -= 1;
        }
        field.lines.start..end
    }

    fn replace(&mut self, index: Option<usize>, new: Vec<String>) {
        match index {
            Some(i) => {
                let range = self.own_lines(i);
                self.lines.splice(range, new);
            }
            None => self.lines.extend(new),
        }
        self.reparse();
    }

    /// The block with every secret `filter` finds masked. Scalars and lists are written
    /// again with the masked values; a secret anywhere else (a key, a map, a line that
    /// cannot be read, a comment) is refused with [`Error::Invalid`], since masking it in
    /// place could break the block.
    pub(crate) fn filtered(&self, filter: &dyn TextFilter) -> Result<Self, Error> {
        let changes = |s: &str| filter.apply(s) != s;
        if !self.lines.iter().any(|l| changes(l)) {
            return Ok(self.clone());
        }
        let mut out = self.clone();
        for field in &self.fields {
            if !self.lines[field.lines.clone()].iter().any(|l| changes(l)) {
                continue;
            }
            if changes(&field.key_raw) {
                return Err(Error::Invalid(UNMASKABLE));
            }
            match &field.value {
                Value::Str(s) => out.set_str(&field.key, &filter.apply(s))?,
                Value::List(items) => {
                    let items: Vec<String> =
                        items.iter().map(|i| filter.apply(i).into_owned()).collect();
                    out.set_list(&field.key, &items)?;
                }
                Value::Null | Value::Other(_) => return Err(Error::Invalid(UNMASKABLE)),
            }
        }
        if out.lines.iter().any(|l| changes(l)) {
            return Err(Error::Invalid(UNMASKABLE));
        }
        Ok(out)
    }

    /// The block with its fences, lines ending in `\n`.
    pub fn render(&self) -> String {
        let mut out = String::from("---\n");
        for line in &self.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(&self.close);
        out.push('\n');
        out
    }
}

impl Default for FrontMatter {
    fn default() -> Self {
        Self::new()
    }
}

fn is_trailing_filler(line: &str) -> bool {
    let t = line.trim();
    t.is_empty() || t.starts_with('#')
}

/// Whether a line that is not a key belongs to the field above it: indented, blank, a
/// comment or a `- ` list item.
fn is_continuation(line: &str) -> bool {
    line.trim().is_empty()
        || line.starts_with([' ', '\t', '#'])
        || line == "-"
        || line.starts_with("- ")
}

/// A key at the start of a line.
struct Key {
    key: String,
    /// Bytes of the line up to the end of the key, quotes included.
    raw_len: usize,
}

/// The key, if the line starts a top-level field: `key:`, `"key":` or `'key':`, the colon
/// followed by a space, a tab or the end of the line.
fn parse_key(line: &str) -> Option<Key> {
    let first = line.chars().next()?;
    let (key, raw_len) = match first {
        '"' => {
            let end = closing_double(line, 1)?;
            (unescape_double(&line[1..end]), end + 1)
        }
        '\'' => {
            let end = closing_single(line, 1)?;
            (line[1..end].replace("''", "'"), end + 1)
        }
        c if c.is_whitespace() || "-#[]{},?&*!|>%@`".contains(c) => return None,
        _ => {
            let bytes = line.as_bytes();
            let colon = (0..bytes.len()).find(|&i| {
                bytes[i] == b':' && matches!(bytes.get(i + 1), None | Some(b' ' | b'\t'))
            })?;
            let key = line[..colon].trim_end();
            if key.is_empty() {
                return None;
            }
            (key.to_owned(), key.len())
        }
    };
    let rest = line[raw_len..].trim_start_matches([' ', '\t']);
    let after = rest.strip_prefix(':')?;
    if !(after.is_empty() || after.starts_with([' ', '\t'])) {
        return None;
    }
    Some(Key { key, raw_len })
}

/// The index of the `"` closing a double-quoted string whose text starts at `from`.
fn closing_double(s: &str, from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// The index of the `'` closing a single-quoted string whose text starts at `from`.
fn closing_single(s: &str, from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            if bytes.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            return Some(i);
        }
        i += 1;
    }
    None
}

fn parse_value(inline: &str, rest: &[String]) -> Value {
    let inline = strip_comment(inline.trim());
    let continuation: Vec<&str> = rest
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if inline.is_empty() {
        if continuation.is_empty() {
            return Value::Null;
        }
        if continuation
            .iter()
            .all(|l| *l == "-" || l.starts_with("- "))
        {
            return Value::List(
                continuation
                    .iter()
                    .map(|l| unquote(strip_comment(l[1..].trim())))
                    .collect(),
            );
        }
        return Value::Other(rest.join("\n"));
    }
    if !continuation.is_empty() || inline.starts_with(['|', '>']) {
        return Value::Other(
            std::iter::once(inline.to_owned())
                .chain(rest.iter().cloned())
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    if inline.starts_with('[') {
        return match parse_flow_list(inline) {
            Some(items) => Value::List(items),
            None => Value::Other(inline.to_owned()),
        };
    }
    if inline.starts_with('{') {
        return Value::Other(inline.to_owned());
    }
    if inline == "~" || inline == "null" {
        return Value::Null;
    }
    Value::Str(unquote(inline))
}

/// Items of a flow list `[a, "b, c", 'd']`; `None` for nested lists or maps, or anything
/// it cannot read.
fn parse_flow_list(s: &str) -> Option<Vec<String>> {
    let inner = s.strip_prefix('[')?.strip_suffix(']')?;
    let mut items = Vec::new();
    let mut i = 0;
    let bytes = inner.as_bytes();
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return Some(items);
        }
        match bytes[i] {
            b'"' => {
                let end = closing_double(inner, i + 1)?;
                items.push(unescape_double(&inner[i + 1..end]));
                i = end + 1;
            }
            b'\'' => {
                let end = closing_single(inner, i + 1)?;
                items.push(inner[i + 1..end].replace("''", "'"));
                i = end + 1;
            }
            b'[' | b'{' => return None,
            b',' => {
                i += 1;
                continue;
            }
            _ => {
                let end = inner[i..].find(',').map_or(inner.len(), |e| i + e);
                let item = inner[i..end].trim();
                if item.contains(['[', ']', '{', '}', '"']) {
                    return None;
                }
                items.push(item.to_owned());
                i = end;
            }
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        match bytes.get(i) {
            None => return Some(items),
            Some(b',') => i += 1,
            Some(_) => return None,
        }
    }
}

/// Cuts a `#comment` (after a space, outside quotes) off a value.
fn strip_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut double = false;
    let mut single = false;
    while i < bytes.len() {
        let b = bytes[i];
        if double {
            match b {
                b'\\' => i += 1,
                b'"' => double = false,
                _ => {}
            }
        } else if single {
            if b == b'\'' {
                single = false;
            }
        } else {
            match b {
                b'"' => double = true,
                b'\'' => single = true,
                b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                    return s[..i].trim_end();
                }
                _ => {}
            }
        }
        i += 1;
    }
    s
}

fn unquote(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('"') && closing_double(s, 1) == Some(s.len() - 1) {
        unescape_double(&s[1..s.len() - 1])
    } else if s.len() >= 2 && s.starts_with('\'') && closing_single(s, 1) == Some(s.len() - 1) {
        s[1..s.len() - 1].replace("''", "'")
    } else {
        s.to_owned()
    }
}

/// The text of a double-quoted YAML string, escapes resolved.
fn unescape_double(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(e) = chars.next() else {
            out.push('\\');
            break;
        };
        let hex = |n: usize, chars: &mut std::str::Chars<'_>| {
            let digits: String = chars.by_ref().take(n).collect();
            u32::from_str_radix(&digits, 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or(digits)
        };
        let simple = match e {
            '0' => Some('\0'),
            'a' => Some('\u{7}'),
            'b' => Some('\u{8}'),
            't' | '\t' => Some('\t'),
            'n' => Some('\n'),
            'v' => Some('\u{b}'),
            'f' => Some('\u{c}'),
            'r' => Some('\r'),
            'e' => Some('\u{1b}'),
            ' ' => Some(' '),
            '"' => Some('"'),
            '/' => Some('/'),
            '\\' => Some('\\'),
            'N' => Some('\u{85}'),
            '_' => Some('\u{a0}'),
            'L' => Some('\u{2028}'),
            'P' => Some('\u{2029}'),
            _ => None,
        };
        if let Some(c) = simple {
            out.push(c);
            continue;
        }
        let width = match e {
            'x' => 2,
            'u' => 4,
            'U' => 8,
            other => {
                out.push('\\');
                out.push(other);
                continue;
            }
        };
        match hex(width, &mut chars) {
            Ok(c) => out.push(c),
            Err(digits) => {
                out.push('\\');
                out.push(e);
                out.push_str(&digits);
            }
        }
    }
    out
}

/// Characters YAML treats as line breaks or that a reader may drop.
fn is_special_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{85}' | '\u{feff}')
}

/// Whether a plain scalar would be read by YAML 1.1 (PyYAML, which Basic Memory uses) as
/// something other than this string: a boolean, null, a number in any base or with `_`
/// or `:`, a date, infinity or not-a-number.
fn yaml11_special(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "y" | "n" | "yes" | "no" | "true" | "false" | "on" | "off" | "null" | "~"
    ) {
        return true;
    }
    let unsigned = lower.trim_start_matches(['+', '-']);
    if matches!(unsigned, ".inf" | ".nan") {
        return true;
    }
    // Numbers of every form YAML 1.1 knows use only these characters and hold a digit.
    if unsigned.bytes().any(|b| b.is_ascii_digit())
        && unsigned
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b"xob._:+-".contains(&b))
    {
        return true;
    }
    // Dates and times start with a four-digit year.
    let b = value.as_bytes();
    b.len() >= 5 && b[..4].iter().all(u8::is_ascii_digit) && b[4] == b'-'
}

/// The value as a YAML scalar: plain when every YAML 1.1 reader takes it back as the same
/// string, double-quoted otherwise.
pub(crate) fn quote(value: &str) -> String {
    let plain_ok = !value.is_empty()
        && value.trim() == value
        && !value.contains(": ")
        && !value.contains(":\t")
        && !value.contains(" #")
        && !value.contains("\t#")
        && !value.ends_with(':')
        && !value.chars().any(is_special_char)
        && !value.starts_with(|c: char| "-?:,[]{}#&*!|>'\"%@`=<".contains(c))
        && !yaml11_special(value);
    if plain_ok {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if is_special_char(c) => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn front(text: &str) -> FrontMatter {
        match locate(text) {
            Some(found) => found.front,
            None => panic!("front matter expected"),
        }
    }

    #[test]
    fn reads_scalars_and_lists() {
        let fm = front(
            "---\ntitle: \"A: b\"\ntype: note\ntags:\n- one\n- 'two'\npaths: [src/**, \"docs/*.md\"]\nmeta:\n  a: 1\n---\nbody",
        );
        assert_eq!(fm.get("title"), Some(&Value::Str("A: b".into())));
        assert_eq!(fm.get("type"), Some(&Value::Str("note".into())));
        assert_eq!(
            fm.get("tags"),
            Some(&Value::List(vec!["one".into(), "two".into()]))
        );
        assert_eq!(
            fm.get("paths"),
            Some(&Value::List(vec!["src/**".into(), "docs/*.md".into()]))
        );
        assert!(matches!(fm.get("meta"), Some(Value::Other(_))));
    }

    #[test]
    fn editing_one_field_keeps_every_other_line() {
        let text = "---\ntitle: Old\n# owner comment\ncustom: { a: 1 }\ntags:\n  - x\npermalink: notes/old\n---\n";
        let mut fm = front(text);
        fm.set_str("title", "New: title").unwrap();
        fm.set_list("tags", &["y".into()]).unwrap();
        fm.set_str("added", "v").unwrap();
        assert_eq!(
            fm.render(),
            "---\ntitle: \"New: title\"\n# owner comment\ncustom: { a: 1 }\ntags:\n- \"y\"\npermalink: notes/old\nadded: v\n---\n"
        );
    }

    #[test]
    fn quoting_reads_back_the_same() {
        for value in [
            "plain",
            "a: b",
            "true",
            "12",
            "#tag",
            "‹secret: x›",
            "say \"hi\"",
            "",
        ] {
            let fm = front(&format!("---\nk: {}\n---\n", quote(value)));
            let expected = if value.is_empty() {
                Value::Str(String::new())
            } else {
                Value::Str(value.into())
            };
            assert_eq!(fm.get("k"), Some(&expected), "{value}");
        }
    }

    #[test]
    fn n2_quoted_keys_are_fields_and_flow_lines_stay_put() {
        let text = "---\ntitle: T\n[a, b]\n{x: 1}\n\"weird: key\": v\n'it''s': w\nnext: n\n---\n";
        let mut fm = front(text);
        assert_eq!(fm.get("weird: key"), Some(&Value::Str("v".into())));
        assert_eq!(fm.get("it's"), Some(&Value::Str("w".into())));
        assert_eq!(fm.get("title"), Some(&Value::Str("T".into())));
        fm.set_str("title", "U").unwrap();
        fm.set_str("weird: key", "z").unwrap();
        fm.remove("next").unwrap();
        assert_eq!(
            fm.render(),
            "---\ntitle: U\n[a, b]\n{x: 1}\n\"weird: key\": z\n'it''s': w\n---\n"
        );
    }

    #[test]
    fn n2_a_header_that_cannot_be_read_refuses_edits() {
        let text = "---\n{\"title\": \"A\"}\n---\n";
        let mut fm = front(text);
        assert!(matches!(
            fm.set_str("title", "B"),
            Err(crate::Error::Invalid(_))
        ));
        assert!(matches!(
            fm.set_list("tags", &[]),
            Err(crate::Error::Invalid(_))
        ));
        assert_eq!(fm.render(), text);
        // A key written twice cannot be edited safely either.
        let mut twice = front("---\ntitle: a\ntitle: b\n---\n");
        assert!(matches!(
            twice.set_str("title", "c"),
            Err(crate::Error::Invalid(_))
        ));
        assert_eq!(twice.render(), "---\ntitle: a\ntitle: b\n---\n");
    }

    #[test]
    fn n3_inline_lists_respect_quotes_and_escapes() {
        let fm = front("---\ntags: [\"a, b\", c, 'd, ''e''', \"x\\\"y, z\"]\n---\n");
        assert_eq!(
            fm.get("tags"),
            Some(&Value::List(vec![
                "a, b".into(),
                "c".into(),
                "d, 'e'".into(),
                "x\"y, z".into()
            ]))
        );
    }

    #[test]
    fn n4_values_yaml_would_read_as_something_else_are_quoted() {
        let table: &[(&str, &str)] = &[
            ("plain words", "plain words"),
            ("Заметка", "Заметка"),
            ("v1.2-beta", "v1.2-beta"),
            ("12:30", "\"12:30\""),
            ("1_000", "\"1_000\""),
            ("0x1F", "\"0x1F\""),
            ("0o17", "\"0o17\""),
            ("0b101", "\"0b101\""),
            ("2026-12-08", "\"2026-12-08\""),
            ("2026-12-08 10:00:00", "\"2026-12-08 10:00:00\""),
            ("1.5", "\"1.5\""),
            ("-1", "\"-1\""),
            ("1e3", "\"1e3\""),
            (".inf", "\".inf\""),
            ("-.Inf", "\"-.Inf\""),
            (".NaN", "\".NaN\""),
            ("yes", "\"yes\""),
            ("No", "\"No\""),
            ("ON", "\"ON\""),
            ("off", "\"off\""),
            ("y", "\"y\""),
            ("N", "\"N\""),
            ("True", "\"True\""),
            ("NULL", "\"NULL\""),
            ("~", "\"~\""),
            ("=x", "\"=x\""),
            ("-x", "\"-x\""),
            ("?x", "\"?x\""),
            (":x", "\":x\""),
            ("@x", "\"@x\""),
            ("`x", "\"`x\""),
            ("%x", "\"%x\""),
            ("&x", "\"&x\""),
            ("*x", "\"*x\""),
            ("!x", "\"!x\""),
            ("|x", "\"|x\""),
            (">x", "\">x\""),
            ("#x", "\"#x\""),
            ("a: b", "\"a: b\""),
            ("a #b", "\"a #b\""),
            ("a\u{2028}b", "\"a\\u2028b\""),
            ("a\u{2029}b", "\"a\\u2029b\""),
            ("a\u{85}b", "\"a\\u0085b\""),
            ("say \"hi\"", "say \"hi\""),
            ("\"hi\"", "\"\\\"hi\\\"\""),
            ("", "\"\""),
        ];
        let mut wrong = Vec::new();
        for (value, expected) in table {
            let got = quote(value);
            if got != *expected {
                wrong.push(format!("{value:?}: wrote {got}, expected {expected}"));
            }
            let fm = front(&format!("---\nk: {got}\n---\n"));
            assert_eq!(fm.get("k"), Some(&Value::Str((*value).into())), "{value:?}");
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn unclosed_block_is_not_front_matter() {
        assert!(locate("---\ntitle: x\nno close").is_none());
        assert!(locate("text\n---\n").is_none());
    }
}
