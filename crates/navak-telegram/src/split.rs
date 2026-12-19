//! Fitting text into Telegram's message length limit.
//!
//! The limit is 4096 characters as Telegram counts them, which is UTF-16 code units: an
//! emoji outside the basic plane takes two. Counting units keeps every piece under the
//! limit whatever the script.

/// Longest message text, in UTF-16 code units.
pub const MAX_TEXT_UNITS: usize = 4096;

/// Length of `text` in UTF-16 code units.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// Splits `text` into pieces of at most `limit` UTF-16 units, at line ends where it can
/// and inside a line only when the line alone is too long (never inside a character).
/// Pieces holding only whitespace are dropped, so an empty or blank text gives no pieces.
pub fn split_text(text: &str, limit: usize) -> Vec<String> {
    let limit = limit.max(2);
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut current_units = 0;
    for line in text.split_inclusive('\n') {
        let units = utf16_len(line);
        if current_units + units <= limit {
            current.push_str(line);
            current_units += units;
            continue;
        }
        if !current.is_empty() {
            parts.push(std::mem::take(&mut current));
        }
        if units <= limit {
            current.push_str(line);
            current_units = units;
            continue;
        }
        // One line longer than the limit: cut it by characters.
        current_units = 0;
        for ch in line.chars() {
            let w = ch.len_utf16();
            if current_units + w > limit {
                parts.push(std::mem::take(&mut current));
                current_units = 0;
            }
            current.push(ch);
            current_units += w;
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
        .into_iter()
        .map(|p| p.trim_end_matches(['\n', '\r']).to_owned())
        .filter(|p| !p.trim().is_empty())
        .collect()
}

/// `text` cut to at most `limit` UTF-16 units, ending in `…` when something was cut.
pub fn truncate_text(text: &str, limit: usize) -> String {
    if utf16_len(text) <= limit {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut units = 0;
    let budget = limit.saturating_sub(1);
    for ch in text.chars() {
        let w = ch.len_utf16();
        if units + w > budget {
            break;
        }
        out.push(ch);
        units += w;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_stays_whole() {
        assert_eq!(split_text("one\ntwo", 4096), vec!["one\ntwo"]);
    }

    #[test]
    fn long_text_is_cut_at_line_ends_under_the_limit() {
        let line = "x".repeat(1000);
        let text = [line.as_str(); 10].join("\n");
        let parts = split_text(&text, MAX_TEXT_UNITS);
        assert_eq!(parts.len(), 3);
        for part in &parts {
            assert!(utf16_len(part) <= MAX_TEXT_UNITS);
            assert!(part.split('\n').all(|l| l == line));
        }
        let rejoined: usize = parts.iter().map(|p| p.matches('x').count()).sum();
        assert_eq!(rejoined, 10_000);
    }

    #[test]
    fn a_single_overlong_line_is_cut_by_characters() {
        let text = "я".repeat(10_000);
        let parts = split_text(&text, MAX_TEXT_UNITS);
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| utf16_len(p) <= MAX_TEXT_UNITS));
        assert_eq!(parts.concat(), text);
    }

    #[test]
    fn surrogate_pairs_are_never_split() {
        let text = "😀".repeat(3000); // 6000 units
        let parts = split_text(&text, MAX_TEXT_UNITS);
        assert_eq!(parts.len(), 2);
        assert_eq!(utf16_len(&parts[0]), 4096);
        assert_eq!(parts.concat(), text);
    }

    #[test]
    fn blank_text_gives_nothing() {
        assert!(split_text("", 10).is_empty());
        assert!(split_text(" \n \n", 10).is_empty());
    }

    #[test]
    fn truncation_marks_the_cut() {
        assert_eq!(truncate_text("abc", 3), "abc");
        let cut = truncate_text(&"a".repeat(5000), MAX_TEXT_UNITS);
        assert_eq!(utf16_len(&cut), MAX_TEXT_UNITS);
        assert!(cut.ends_with('…'));
    }
}
