//! New notes: drafts, their text and safe file names.

use crate::Error;
use crate::TextFilter;
use crate::frontmatter::FrontMatter;
use crate::text::is_reserved_name;

/// Longest file name made from a title, in characters, before `.md` and a number.
const MAX_NAME_CHARS: usize = 100;
/// Longest title proposed from captured text, in characters.
const MAX_PROPOSED_TITLE: usize = 60;

/// Changes to an existing note; `None` leaves that part as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoteUpdate {
    /// A new `title` field.
    pub title: Option<String>,
    /// A new `tags` field.
    pub tags: Option<Vec<String>>,
    /// A new body (everything after the front matter).
    pub body: Option<String>,
}

/// A note held in memory until [`super::MemoryDir::commit_draft`] writes it: what a quick
/// capture from a session produces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// The title; also gives the file name.
    pub title: String,
    /// The folder inside the notes folder, `/` between names; empty for the top.
    pub folder: String,
    /// The captured text.
    pub text: String,
    /// Tags for the `tags` field.
    pub tags: Vec<String>,
    /// Where the text came from, such as a session link; written as the `source` field.
    pub source: Option<String>,
}

impl Draft {
    /// A draft from captured text. Without a title, one is proposed from the first line
    /// of the text that has words in it.
    pub fn capture(
        text: impl Into<String>,
        source: Option<String>,
        title: Option<String>,
        folder: Option<String>,
    ) -> Self {
        let text = text.into();
        let title = title
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| propose_title(&text));
        Self {
            title,
            folder: folder.unwrap_or_default(),
            text,
            tags: Vec::new(),
            source,
        }
    }

    /// The note's text: front matter with `title`, `type: note`, `tags` and `source`, a
    /// heading, the captured text and empty `Observations` and `Relations` sections to
    /// fill in. The title, tags, source and text go through `filter`.
    pub fn render(&self, filter: &dyn TextFilter) -> Result<String, Error> {
        let title = filter.apply(self.title.trim()).into_owned();
        let title = title.trim();
        if title.is_empty() {
            return Err(Error::Invalid("empty title"));
        }
        let title_line: String = title.lines().collect::<Vec<_>>().join(" ");
        let mut front = FrontMatter::new();
        front.set_str("title", &title_line)?;
        front.set_str("type", "note")?;
        if !self.tags.is_empty() {
            let tags: Vec<String> = self
                .tags
                .iter()
                .map(|t| filter.apply(t).into_owned())
                .collect();
            front.set_list("tags", &tags)?;
        }
        if let Some(source) = &self.source {
            front.set_str("source", &filter.apply(source))?;
        }
        let text = filter.apply(self.text.trim_end());
        let mut out = front.render();
        out.push('\n');
        out.push_str("# ");
        out.push_str(&title_line);
        out.push_str("\n\n");
        if !text.trim().is_empty() {
            out.push_str(&text);
            out.push_str("\n\n");
        }
        out.push_str("## Observations\n\n## Relations\n");
        Ok(out)
    }
}

fn propose_title(text: &str) -> String {
    let line = text
        .lines()
        .map(|l| {
            l.trim()
                .trim_start_matches(['#', '-', '*', '>', ' '])
                .trim()
        })
        .find(|l| l.chars().any(char::is_alphanumeric))
        .unwrap_or("");
    let mut title: String = line.chars().take(MAX_PROPOSED_TITLE).collect();
    if line.chars().count() > MAX_PROPOSED_TITLE {
        // Cut at a word boundary when there is one.
        if let Some(space) = title.rfind(' ').filter(|&i| i > MAX_PROPOSED_TITLE / 2) {
            title.truncate(space);
        }
        title.push('…');
    }
    if title.is_empty() {
        "Note".to_owned()
    } else {
        title
    }
}

/// A file name stem (without `.md`) made from a title, safe on Windows: characters Windows
/// refuses and control characters become spaces, runs of spaces become one, trailing dots
/// and spaces go, a device name (`CON`, `nul`, `COM1` …) gets `_` added, and the name is cut
/// to 100 characters. Letters of any script, Cyrillic included, are kept. An empty result
/// becomes `Note`.
pub fn safe_file_name(title: &str) -> String {
    let replaced: String = title
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let mut name = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    // A leading dot would hide the note.
    name = name.trim_start_matches(['.', ' ']).to_owned();
    if name.chars().count() > MAX_NAME_CHARS {
        name = name.chars().take(MAX_NAME_CHARS).collect();
    }
    let trimmed = name.trim_end_matches(['.', ' ']).to_owned();
    let mut name = if trimmed.is_empty() {
        "Note".to_owned()
    } else {
        trimmed
    };
    if is_reserved_name(&name) {
        // Windows reads the part before the first dot, so the mark goes there.
        let stem_end = name.find('.').unwrap_or(name.len());
        name.insert(stem_end, '_');
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NoFilter;

    #[test]
    fn file_names_are_safe_on_windows() {
        assert_eq!(
            safe_file_name("a/b\\c:d*e?f\"g<h>i|j"),
            "a b c d e f g h i j"
        );
        assert_eq!(safe_file_name("CON"), "CON_");
        assert_eq!(safe_file_name("con.md"), "con_.md");
        assert!(!is_reserved_name(&format!(
            "{}.md",
            safe_file_name("nul.txt")
        )));
        assert_eq!(safe_file_name("lpt1"), "lpt1_");
        assert_eq!(safe_file_name("trailing... "), "trailing");
        assert_eq!(safe_file_name("..hidden"), "hidden");
        assert_eq!(safe_file_name("Заметка о Caddy"), "Заметка о Caddy");
        assert_eq!(safe_file_name("  \t "), "Note");
        assert_eq!(safe_file_name("..."), "Note");
        let long = "я".repeat(300);
        assert_eq!(safe_file_name(&long).chars().count(), 100);
    }

    #[test]
    fn capture_proposes_a_title_and_renders_the_format() {
        let d = Draft::capture(
            "## Как перезапустить Caddy\nsudo caddy reload",
            None,
            None,
            None,
        );
        assert_eq!(d.title, "Как перезапустить Caddy");
        let Ok(text) = d.render(&NoFilter) else {
            panic!("renders");
        };
        assert_eq!(
            text,
            "---\ntitle: Как перезапустить Caddy\ntype: note\n---\n\n# Как перезапустить Caddy\n\n## Как перезапустить Caddy\nsudo caddy reload\n\n## Observations\n\n## Relations\n"
        );
    }
}
