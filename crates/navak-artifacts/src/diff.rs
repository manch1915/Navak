use similar::{ChangeTag, TextDiff};

/// How one line differs between two versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineChange {
    /// Present in both versions.
    Equal,
    /// Only in the newer version.
    Insert,
    /// Only in the older version.
    Delete,
}

/// One line of a line diff, with line numbers counted from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    /// Kind of change.
    pub change: LineChange,
    /// Line number in the older version, if the line is there.
    pub old_line: Option<usize>,
    /// Line number in the newer version, if the line is there.
    pub new_line: Option<usize>,
    /// Line text without the line ending.
    pub text: String,
}

/// Line diff of two versions of an artifact source.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VersionDiff {
    /// Every line of both versions in display order.
    pub lines: Vec<DiffLine>,
    /// Number of inserted lines.
    pub inserted: usize,
    /// Number of deleted lines.
    pub deleted: usize,
}

impl VersionDiff {
    /// True when the two sources are line-for-line equal.
    pub fn is_unchanged(&self) -> bool {
        self.inserted == 0 && self.deleted == 0
    }
}

/// Compares two sources line by line.
pub fn diff_sources(old: &str, new: &str) -> VersionDiff {
    let diff = TextDiff::from_lines(old, new);
    let mut out = VersionDiff::default();
    for change in diff.iter_all_changes() {
        let change_kind = match change.tag() {
            ChangeTag::Equal => LineChange::Equal,
            ChangeTag::Insert => {
                out.inserted += 1;
                LineChange::Insert
            }
            ChangeTag::Delete => {
                out.deleted += 1;
                LineChange::Delete
            }
        };
        let text = change.value();
        let text = text
            .strip_suffix('\n')
            .map(|t| t.strip_suffix('\r').unwrap_or(t))
            .unwrap_or(text);
        out.lines.push(DiffLine {
            change: change_kind,
            old_line: change.old_index().map(|i| i + 1),
            new_line: change.new_index().map(|i| i + 1),
            text: text.to_owned(),
        });
    }
    out
}

/// Unified diff text, for copying or exporting a comparison.
pub fn unified_diff(old: &str, new: &str, old_name: &str, new_name: &str) -> String {
    TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(old_name, new_name)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_marks_inserted_and_deleted_lines_with_numbers() {
        let diff = diff_sources("a\nb\nc\n", "a\nB\nc\nd\n");
        assert_eq!(diff.inserted, 2);
        assert_eq!(diff.deleted, 1);
        let deleted: Vec<_> = diff
            .lines
            .iter()
            .filter(|l| l.change == LineChange::Delete)
            .collect();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].text, "b");
        assert_eq!(deleted[0].old_line, Some(2));
        assert_eq!(deleted[0].new_line, None);
        let last = diff.lines.last().cloned();
        assert_eq!(
            last,
            Some(DiffLine {
                change: LineChange::Insert,
                old_line: None,
                new_line: Some(4),
                text: "d".into()
            })
        );
    }

    #[test]
    fn equal_sources_are_unchanged_and_crlf_is_trimmed() {
        let diff = diff_sources("x\r\ny\r\n", "x\r\ny\r\n");
        assert!(diff.is_unchanged());
        assert_eq!(diff.lines[0].text, "x");
    }

    #[test]
    fn unified_diff_has_headers_and_hunks() {
        let text = unified_diff("a\nb\n", "a\nc\n", "v1", "v2");
        assert!(text.contains("--- v1"));
        assert!(text.contains("+++ v2"));
        assert!(text.contains("-b"));
        assert!(text.contains("+c"));
    }
}
