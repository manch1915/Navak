//! The replacement dictionary: how a word was heard → how it must be written.
//!
//! File format (`voice/replacements.toml` in the settings folder):
//!
//! ```toml
//! [[replace]]
//! from = "навак"
//! to = "Navak"
//!
//! [[replace]]
//! from = "ворк три"
//! to = "worktree"
//!
//! [[replace]]
//! from = "PR"
//! to = "pull request"
//! case_sensitive = true
//! ```
//!
//! Rules match whole words only. A space in `from` matches any run of whitespace. Matching is
//! case-insensitive unless `case_sensitive = true`. Longer rules win over shorter ones that start
//! at the same place, and replaced text is never matched again.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Result, VoiceError};

/// Where the dictionary lives, given the settings folder (`Paths::config_dir`).
pub fn replacements_path(config_dir: &Path) -> PathBuf {
    config_dir.join("voice").join("replacements.toml")
}

/// One rule of the dictionary.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replacement {
    /// Text as the recognizer writes it.
    pub from: String,
    /// Text to put in its place.
    pub to: String,
    /// Match letter case exactly. Off by default.
    #[serde(default)]
    pub case_sensitive: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DictionaryFile {
    #[serde(default)]
    replace: Vec<Replacement>,
}

/// A set of replacement rules applied to a transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Replacements {
    // Sorted by pattern length, longest first, so "ворк три" beats "ворк".
    rules: Vec<Replacement>,
}

impl Replacements {
    /// Builds a dictionary from rules. Rules with an empty or blank `from` are dropped.
    pub fn new(rules: Vec<Replacement>) -> Self {
        let mut rules: Vec<Replacement> = rules
            .into_iter()
            .filter(|r| !r.from.trim().is_empty())
            .collect();
        rules.sort_by_key(|r| std::cmp::Reverse(r.from.chars().count()));
        Self { rules }
    }

    /// Parses the TOML text of a dictionary file. `origin` names the file in errors.
    ///
    /// # Errors
    /// [`VoiceError::DictionaryParse`] on invalid TOML or unknown keys.
    pub fn parse(text: &str, origin: &Path) -> Result<Self> {
        let file: DictionaryFile =
            toml::from_str(text).map_err(|e| VoiceError::DictionaryParse {
                path: origin.to_path_buf(),
                message: e.message().to_owned(),
            })?;
        Ok(Self::new(file.replace))
    }

    /// Reads the dictionary from `path`. A missing file is an empty dictionary.
    ///
    /// # Errors
    /// [`VoiceError::DictionaryRead`] when the file exists but cannot be read,
    /// [`VoiceError::DictionaryParse`] when it is not a valid dictionary.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text, path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(VoiceError::DictionaryRead {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Number of rules.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Whether there are no rules.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The prompt that nudges the recognizer toward the right spelling of the dictionary terms:
    /// every distinct `to` (longest rule first), joined with commas. NUL bytes are removed because the
    /// recognizer takes a C string.
    pub fn prompt(&self) -> String {
        let mut seen: Vec<&str> = Vec::new();
        for r in &self.rules {
            let t = r.to.trim();
            if !t.is_empty() && !seen.contains(&t) {
                seen.push(t);
            }
        }
        seen.join(", ").replace('\0', "")
    }

    /// Applies every rule to `text` in one left-to-right pass.
    pub fn apply(&self, text: &str) -> String {
        if self.rules.is_empty() {
            return text.to_owned();
        }
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < chars.len() {
            let at_word_start = i == 0 || !is_word_char(chars[i - 1].1);
            let hit = if at_word_start {
                self.rules
                    .iter()
                    .find_map(|r| match_rule(&chars, i, r).map(|end| (r, end)))
            } else {
                None
            };
            match hit {
                Some((rule, end)) => {
                    out.push_str(&rule.to);
                    i = end;
                }
                None => {
                    out.push(chars[i].1);
                    i += 1;
                }
            }
        }
        out
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn same_char(a: char, b: char, case_sensitive: bool) -> bool {
    if case_sensitive {
        a == b
    } else {
        a == b || a.to_lowercase().eq(b.to_lowercase())
    }
}

/// Tries `rule` at char position `start`; returns the char index just past the match.
fn match_rule(chars: &[(usize, char)], start: usize, rule: &Replacement) -> Option<usize> {
    let mut i = start;
    let mut pattern = rule.from.trim().chars().peekable();
    while let Some(p) = pattern.next() {
        if p.is_whitespace() {
            // Collapse whitespace in the pattern and require at least one in the text.
            while pattern.peek().is_some_and(|c| c.is_whitespace()) {
                pattern.next();
            }
            if !chars.get(i).is_some_and(|(_, c)| c.is_whitespace()) {
                return None;
            }
            while chars.get(i).is_some_and(|(_, c)| c.is_whitespace()) {
                i += 1;
            }
            continue;
        }
        let (_, c) = chars.get(i)?;
        if !same_char(*c, p, rule.case_sensitive) {
            return None;
        }
        i += 1;
    }
    // Whole words only: the match must not run into the next word.
    if chars.get(i).is_some_and(|(_, c)| is_word_char(*c)) {
        return None;
    }
    Some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(from: &str, to: &str) -> Replacement {
        Replacement {
            from: from.into(),
            to: to.into(),
            case_sensitive: false,
        }
    }

    fn dict() -> Replacements {
        Replacements::new(vec![
            rule("навак", "Navak"),
            rule("клиппи", "clippy"),
            rule("ворк три", "worktree"),
            rule("ворк", "work"),
            Replacement {
                from: "PR".into(),
                to: "pull request".into(),
                case_sensitive: true,
            },
        ])
    }

    #[test]
    fn replaces_a_term() {
        assert_eq!(dict().apply("открой навак"), "открой Navak");
    }

    #[test]
    fn case_insensitive_by_default_for_cyrillic() {
        assert_eq!(
            dict().apply("Навак и НАВАК и наВак"),
            "Navak и Navak и Navak"
        );
    }

    #[test]
    fn respects_word_boundaries() {
        // Part of a longer word must stay as is, on either side.
        assert_eq!(dict().apply("навакы и бенавак"), "навакы и бенавак");
        assert_eq!(dict().apply("навак_test"), "навак_test");
    }

    #[test]
    fn punctuation_is_a_boundary() {
        assert_eq!(
            dict().apply("навак, клиппи! (навак)"),
            "Navak, clippy! (Navak)"
        );
    }

    #[test]
    fn case_sensitive_rule_only_matches_exact_case() {
        assert_eq!(
            dict().apply("PR готов, pr нет"),
            "pull request готов, pr нет"
        );
    }

    #[test]
    fn longer_rule_wins_and_spaces_match_any_whitespace() {
        assert_eq!(dict().apply("создай ворк  три"), "создай worktree");
        assert_eq!(dict().apply("ворк закончен"), "work закончен");
    }

    #[test]
    fn replaced_text_is_not_replaced_again() {
        let d = Replacements::new(vec![rule("a", "b"), rule("b", "c")]);
        assert_eq!(d.apply("a b"), "b c");
    }

    #[test]
    fn empty_dictionary_keeps_text() {
        assert_eq!(Replacements::default().apply("навак"), "навак");
    }

    #[test]
    fn blank_rules_are_dropped() {
        let d = Replacements::new(vec![rule("  ", "x"), rule("", "y")]);
        assert!(d.is_empty());
    }

    #[test]
    fn prompt_lists_distinct_targets() {
        let d = Replacements::new(vec![
            rule("навак", "Navak"),
            rule("новак", "Navak"),
            rule("клиппи", "clippy\0"),
        ]);
        let p = d.prompt();
        assert_eq!(p.matches("Navak").count(), 1);
        assert!(p.contains("clippy"));
        assert!(!p.contains('\0'));
    }

    #[test]
    fn parses_the_settings_file() {
        let text = r#"
[[replace]]
from = "навак"
to = "Navak"

[[replace]]
from = "PR"
to = "pull request"
case_sensitive = true
"#;
        let d = Replacements::parse(text, Path::new("replacements.toml")).unwrap();
        assert_eq!(d.len(), 2);
        assert_eq!(d.apply("навак PR"), "Navak pull request");
    }

    #[test]
    fn unknown_key_is_an_error() {
        let text = "[[replace]]\nfrom = \"a\"\nto = \"b\"\nregex = true\n";
        let err = Replacements::parse(text, Path::new("r.toml")).unwrap_err();
        assert!(matches!(err, VoiceError::DictionaryParse { .. }));
    }

    #[test]
    fn load_reads_a_file_and_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = replacements_path(dir.path());
        assert!(Replacements::load(&path).unwrap().is_empty());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[[replace]]\nfrom = \"навак\"\nto = \"Navak\"\n").unwrap();
        assert_eq!(Replacements::load(&path).unwrap().apply("навак"), "Navak");
    }

    #[test]
    fn path_is_under_voice_folder() {
        let p = replacements_path(Path::new("cfg"));
        assert!(p.ends_with("voice/replacements.toml") || p.ends_with("voice\\replacements.toml"));
    }
}
