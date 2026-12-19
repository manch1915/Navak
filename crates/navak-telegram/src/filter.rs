//! The one gate every outgoing text passes: secrets and file paths are masked before
//! anything reaches Telegram's servers.

use std::sync::LazyLock;

use navak_redact::Redactor;
use regex::Regex;

use crate::types::InlineKeyboard;

/// What every outgoing text goes through before it is sent: message texts, status edits,
/// button labels and button answers.
pub trait TextFilter: Send + Sync {
    /// The text as it may leave the machine.
    fn filter(&self, text: &str) -> String;
}

impl<T: TextFilter + ?Sized> TextFilter for std::sync::Arc<T> {
    fn filter(&self, text: &str) -> String {
        (**self).filter(text)
    }
}

/// Text that has passed a [`TextFilter`]. The only way to make one is
/// [`FilteredText::from_filter`], and every method that puts text into a message takes this
/// type, so unfiltered text cannot be sent by mistake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredText(String);

impl FilteredText {
    /// Runs `text` through `filter`.
    pub fn from_filter(filter: &dyn TextFilter, text: &str) -> Self {
        Self(filter.filter(text))
    }

    /// The filtered text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Wraps a text this crate already filtered or derived from filtered text (a split
    /// part, a cut status line).
    pub(crate) fn from_filtered(text: String) -> Self {
        Self(text)
    }
}

/// An inline keyboard whose labels have passed a [`TextFilter`]; made only by
/// [`FilteredKeyboard::from_filter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredKeyboard(InlineKeyboard);

impl FilteredKeyboard {
    /// Runs every label of `keyboard` through `filter`.
    pub fn from_filter(filter: &dyn TextFilter, mut keyboard: InlineKeyboard) -> Self {
        for row in &mut keyboard.rows {
            for button in row.iter_mut() {
                button.text = filter.filter(&button.text);
            }
        }
        Self(keyboard)
    }

    /// No buttons; sending it removes a message's keyboard.
    pub fn empty() -> Self {
        Self(InlineKeyboard::empty())
    }

    /// The keyboard.
    pub fn as_keyboard(&self) -> &InlineKeyboard {
        &self.0
    }

    /// Retains the positive decision only when its card and its label are both intact.
    pub(crate) fn guard_button(&mut self, key: &str, label: &str, intact: bool) -> bool {
        let mut shown = false;
        for row in &mut self.0.rows {
            row.retain(|button| {
                if button.callback_data != key {
                    return true;
                }
                shown = intact && button.text == label;
                shown
            });
        }
        self.0.rows.retain(|row| !row.is_empty());
        shown
    }
}

/// Masks secrets with [`navak_redact`] and then file paths with [`mask_paths`].
#[derive(Debug)]
pub struct RedactFilter {
    redactor: Redactor,
}

impl RedactFilter {
    /// A filter around a configured redactor (rules plus the known values from the
    /// credential store, which should include the bot token itself).
    pub fn new(redactor: Redactor) -> Self {
        Self { redactor }
    }

    /// The redactor, for refreshing its known values.
    pub fn redactor_mut(&mut self) -> &mut Redactor {
        &mut self.redactor
    }
}

impl TextFilter for RedactFilter {
    fn filter(&self, text: &str) -> String {
        mask_paths(&self.redactor.redact(text).text)
    }
}

/// Masks only file paths; for callers whose texts are fixed strings with no secrets.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlainFilter;

impl TextFilter for PlainFilter {
    fn filter(&self, text: &str) -> String {
        mask_paths(text)
    }
}

/// Label that replaces a masked path.
const PATH_LABEL: &str = "‹path›";

// Drive paths (`C:\x`, `c:/x`), UNC paths (`\\server\share`), home-relative (`~/x`, `~\x`),
// paths rooted at `\` without a drive (`\Users\name\x`) and absolute Unix paths under the
// usual roots. A path runs to the next whitespace or quote; a following word that itself
// reaches a separator (`My Documents\x`) continues it. A rooted path needs a lead before
// it (start, space, bracket, `=`, quote or `:`), so a URL (`host/data/x`) and a relative
// path (`src/main.rs`) are left alone. The `regex` crate matches in linear time.
static PATHS: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)(?:"#,
        r#"\b[a-z]:[\\/]"#,
        r#"|\\\\[^\s\\/"'<>|]+[\\/]"#,
        r#"|~[\\/]"#,
        r#"|(?:^|[\s(\[='"`:])\\[^\s\\/"'<>|`:]+\\"#,
        r#"|(?:^|[\s(\[='"`:])/(?:home|users|root|tmp|var|etc|opt|mnt|srv|private|usr|volumes|media|workspaces?|data|run|c|d)/"#,
        r#")[^\s"'<>|`]*(?: [^\s"'<>|`\\/]+[\\/][^\s"'<>|`]*)*"#,
    ))
    .ok()
});

/// `text` with file paths replaced by `‹path›`.
///
/// A heuristic: drive, UNC and home paths and absolute Unix paths under common roots are
/// found; a bare relative path such as `src/main.rs` is left alone, it names no machine.
/// If the expression cannot be built, every `\` and `/` run is treated as suspect and the
/// whole text is replaced, so a failure never lets a path through.
pub fn mask_paths(text: &str) -> String {
    let Some(re) = PATHS.as_ref() else {
        return if text.contains(['\\', '/']) {
            PATH_LABEL.to_owned()
        } else {
            text.to_owned()
        };
    };
    re.replace_all(text, |caps: &regex::Captures<'_>| {
        let whole = caps.get(0).map_or("", |m| m.as_str());
        // Keep the separator the Unix branch consumed before the slash.
        let lead: String = whole
            .chars()
            .take_while(|c| c.is_whitespace() || "([='\"`:".contains(*c))
            .collect();
        format!("{lead}{PATH_LABEL}")
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_redact::{KnownSecrets, Lang, Rules};

    #[test]
    fn masks_windows_unc_home_and_unix_paths() {
        let text = r"saved C:\Users\owner\proj\a.rs and d:/x/y, \\nas\share\f.txt, ~/notes /home/l/x (/Users/l/y)";
        let out = mask_paths(text);
        for leaked in ["owner", "d:/x", "nas", "notes", "/home", "/Users"] {
            assert!(!out.contains(leaked), "{leaked} in {out}");
        }
        assert!(out.starts_with("saved ‹path› and ‹path›"));
        assert!(out.ends_with("‹path›"), "{out}");
    }

    #[test]
    fn masks_rootless_colon_led_spaced_paths_and_more_roots() {
        let cases = [
            r"opened \Users\name\x today",
            "error:/home/name/x failed",
            "at /Volumes/name/x",
            "at /media/name/x",
            "at /mnt/name/x",
            "at /workspace/name/x",
            "at /data/name/x",
            "at /opt/name/x",
            "at /var/name/x",
            "at /tmp/name/x",
            "at /root/name/x",
            r"saved C:\Users\name\My Documents\x.txt now",
        ];
        for text in cases {
            let out = mask_paths(text);
            for leaked in ["name", "Documents", "x.txt"] {
                assert!(!out.contains(leaked), "{leaked} left in {out:?}");
            }
            assert!(out.contains("‹path›"), "{out:?}");
        }
        assert_eq!(
            mask_paths("error:/home/name/x failed"),
            "error:‹path› failed"
        );
        assert_eq!(
            mask_paths(r"saved C:\Users\name\My Documents\x.txt now"),
            "saved ‹path› now"
        );
    }

    #[test]
    fn leaves_relative_paths_urls_and_prose() {
        let text = r"edited src/main.rs and a\b.rs, see https://example.com/data/a and http://host/home/x, ratio 1/2, C: drive, note: done";
        assert_eq!(mask_paths(text), text);
    }

    #[test]
    fn redact_filter_masks_secrets_and_paths() {
        let known = KnownSecrets::from_values(["123456:AAH-zq7-hidden-value-xyz"]);
        let redactor = Redactor::new(Rules::builtin().unwrap(), known, Lang::En);
        let filter = RedactFilter::new(redactor);
        let out = filter.filter(r"token 123456:AAH-zq7-hidden-value-xyz in C:\work\app\.env");
        assert!(!out.contains("zq7-hidden"));
        assert!(!out.contains(r"C:\work"));
        assert!(out.contains("‹path›"));
    }
}
