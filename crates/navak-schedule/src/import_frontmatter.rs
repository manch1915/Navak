//! A forgiving reader for the YAML header of a task file.
//!
//! Only the top-level `name` and `description` keys matter, so this is not a YAML parser:
//! it reads `key: value` lines, quoted values and `|` / `>` blocks, ignores keys it does
//! not know and reports, rather than refuses, lines it cannot read.

/// What the header of one file gave.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Parsed {
    /// Whether the file starts with a `---` header that is closed.
    pub(crate) header: HeaderKind,
    pub(crate) name: Option<String>,
    pub(crate) description: Option<String>,
    /// Some lines of the header could not be read.
    pub(crate) broken_lines: bool,
    /// The file text after the header, trimmed.
    pub(crate) body: String,
}

/// Whether and how the file has a header.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeaderKind {
    /// No `---` on the first line: the whole file is the prompt.
    #[default]
    None,
    /// A header between two `---` lines.
    Closed,
    /// A `---` first line that is never closed: the whole file is kept as the prompt.
    Unclosed,
}

/// Splits `text` into header fields and body. Line endings are already `\n`.
pub(crate) fn parse(text: &str) -> Parsed {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split('\n');
    let first = lines.next().unwrap_or("");
    if first.trim_end() != "---" {
        return Parsed {
            body: text.trim().to_owned(),
            ..Parsed::default()
        };
    }
    let rest: Vec<&str> = lines.collect();
    let Some(end) = rest
        .iter()
        .position(|line| matches!(line.trim_end(), "---" | "..."))
    else {
        return Parsed {
            header: HeaderKind::Unclosed,
            body: text.trim().to_owned(),
            ..Parsed::default()
        };
    };
    let mut parsed = Parsed {
        header: HeaderKind::Closed,
        body: rest[end + 1..].join("\n").trim().to_owned(),
        ..Parsed::default()
    };
    read_fields(&rest[..end], &mut parsed);
    parsed
}

fn read_fields(lines: &[&str], parsed: &mut Parsed) {
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            // An indented line that no key above claimed: a nested value of an unknown key
            // is fine, anything else is unreadable.
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            parsed.broken_lines = true;
            continue;
        };
        let key = key.trim();
        if key.is_empty() || key.contains(char::is_whitespace) {
            parsed.broken_lines = true;
            continue;
        }
        let value = value.trim();
        // Lines indented under this key belong to its value.
        let start = i;
        while i < lines.len() && (lines[i].trim().is_empty() || lines[i].starts_with([' ', '\t'])) {
            i += 1;
        }
        let continuation = &lines[start..i];
        let slot = match key {
            "name" => &mut parsed.name,
            "description" => &mut parsed.description,
            _ => continue,
        };
        match scalar(value, continuation) {
            Some(text) => {
                let text = text.trim().to_owned();
                *slot = (!text.is_empty()).then_some(text);
            }
            None => parsed.broken_lines = true,
        }
    }
}

/// The value of a key: inline, quoted or a block. `None` when it cannot be read.
fn scalar(value: &str, continuation: &[&str]) -> Option<String> {
    let block: Vec<&str> = continuation.iter().map(|l| l.trim()).collect();
    if let Some(indicator) = value.strip_prefix(['|', '>']) {
        let indicator = indicator.trim();
        if !indicator
            .chars()
            .all(|c| matches!(c, '-' | '+' | '1'..='9'))
        {
            return None;
        }
        let sep = if value.starts_with('|') { "\n" } else { " " };
        let lines: Vec<&str> = continuation
            .iter()
            .map(|l| l.trim_end())
            .skip_while(|l| l.is_empty())
            .collect();
        let indent = lines
            .iter()
            .filter(|l| !l.is_empty())
            .map(|l| l.len() - l.trim_start().len())
            .min()
            .unwrap_or(0);
        let lines: Vec<&str> = lines
            .iter()
            .map(|l| l.get(indent..).unwrap_or(""))
            .collect();
        return Some(lines.join(sep));
    }
    let mut text = value.to_owned();
    for line in block.iter().filter(|l| !l.is_empty()) {
        text.push(' ');
        text.push_str(line);
    }
    if let Some(inner) = text.strip_prefix('"') {
        return double_quoted(inner);
    }
    if let Some(inner) = text.strip_prefix('\'') {
        let inner = inner.strip_suffix('\'')?;
        return Some(inner.replace("''", "'"));
    }
    // A plain scalar may carry a trailing comment.
    let text = match text.find(" #") {
        Some(at) => &text[..at],
        None => &text,
    };
    Some(text.to_owned())
}

fn double_quoted(inner: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return chars.as_str().trim().is_empty().then_some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            },
            other => out.push(other),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_header_gives_name_description_and_body() {
        let p = parse("---\nname: daily-pack\ndescription: Collect the pack\n---\n\nDo it.\n");
        assert_eq!(p.header, HeaderKind::Closed);
        assert_eq!(p.name.as_deref(), Some("daily-pack"));
        assert_eq!(p.description.as_deref(), Some("Collect the pack"));
        assert_eq!(p.body, "Do it.");
        assert!(!p.broken_lines);
    }

    #[test]
    fn quoted_and_block_values_are_read() {
        let p = parse(
            "---\nname: \"a \\\"b\\\"\"\ndescription: |\n  line one\n  line two\nextra:\n  nested: 1\n---\nx",
        );
        assert_eq!(p.name.as_deref(), Some("a \"b\""));
        assert_eq!(p.description.as_deref(), Some("line one\nline two"));
        assert!(!p.broken_lines);
        let p = parse("---\nname: 'it''s'\ndescription: >-\n  folded\n  text\n---\nx");
        assert_eq!(p.name.as_deref(), Some("it's"));
        assert_eq!(p.description.as_deref(), Some("folded text"));
    }

    #[test]
    fn no_header_keeps_the_whole_text() {
        let p = parse("\u{feff}Just a prompt\n");
        assert_eq!(p.header, HeaderKind::None);
        assert_eq!(p.body, "Just a prompt");
    }

    #[test]
    fn an_unclosed_header_keeps_the_whole_text() {
        let p = parse("---\nname: x\nbody");
        assert_eq!(p.header, HeaderKind::Unclosed);
        assert_eq!(p.name, None);
        assert_eq!(p.body, "---\nname: x\nbody");
    }

    #[test]
    fn unreadable_lines_are_reported_and_the_rest_kept() {
        let p = parse("---\nname: ok\n[broken\ndescription: \"unterminated\n---\nbody");
        assert!(p.broken_lines);
        assert_eq!(p.name.as_deref(), Some("ok"));
        assert_eq!(p.description, None);
        assert_eq!(p.body, "body");
    }
}
