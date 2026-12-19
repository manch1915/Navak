//! `http(s)://` addresses in a terminal line: where they are, and whether
//! one is fit to hand to the system's browser.

use std::ops::Range;

/// The longest address the window opens.
pub const MAX_URL: usize = 2048;

/// Characters that end an address in running text.
fn ends_address(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(ch, '<' | '>' | '"' | '`' | '{' | '}' | '|' | '\\' | '^')
}

/// Byte ranges of the `http://` and `https://` addresses in `text`, without
/// the punctuation that ends a sentence around them.
pub fn find(text: &str) -> Vec<Range<usize>> {
    let lower = text.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut from = 0;
    while from < text.len() {
        let next = ["https://", "http://"]
            .iter()
            .filter_map(|scheme| {
                lower[from..]
                    .find(scheme)
                    .map(|at| (from + at, scheme.len()))
            })
            .min_by_key(|(at, _)| *at);
        let Some((start, scheme_len)) = next else {
            break;
        };
        let mut end = start + scheme_len;
        for (offset, ch) in text[end..].char_indices() {
            if ends_address(ch) {
                end += offset;
                break;
            }
            if offset + ch.len_utf8() == text.len() - end {
                end = text.len();
                break;
            }
        }
        let end = trim_end(&text[start..end]) + start;
        if end > start + scheme_len {
            found.push(start..end);
        }
        from = end.max(start + scheme_len);
    }
    found
}

/// The length of `address` without the punctuation after it: `.`, `,`,
/// `;`, `:`, `!`, `?`, quotes, and a closing bracket that opened before it.
fn trim_end(address: &str) -> usize {
    let mut end = address.len();
    loop {
        let Some(last) = address[..end].chars().next_back() else {
            return end;
        };
        let unmatched = |open: char, close: char| {
            last == close && {
                let part = &address[..end];
                part.matches(open).count() < part.matches(close).count()
            }
        };
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*')
            || unmatched('(', ')')
            || unmatched('[', ']')
        {
            end -= last.len_utf8();
        } else {
            return end;
        }
    }
}

/// `address` when it may go to the system's browser: `http` or `https`, a
/// host, no spaces or control characters, at most [`MAX_URL`] bytes.
pub fn safe(address: &str) -> Option<String> {
    if address.len() > MAX_URL
        || address
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    let lower = address.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or_default();
    if host.is_empty() || host.starts_with(':') {
        return None;
    }
    Some(address.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str) -> Vec<&str> {
        find(text).into_iter().map(|range| &text[range]).collect()
    }

    #[test]
    fn addresses_are_found_without_the_sentence_around_them() {
        assert_eq!(
            shown("see https://example.com/a?b=1. and (http://x.org/p_(1)) or HTTPS://Y.io!"),
            [
                "https://example.com/a?b=1",
                "http://x.org/p_(1)",
                "HTTPS://Y.io"
            ]
        );
        assert_eq!(shown("http://"), Vec::<&str>::new());
        assert_eq!(shown("ftp://a.b file://c"), Vec::<&str>::new());
        assert_eq!(shown("x https://a.b/путь"), ["https://a.b/путь"]);
        assert_eq!(shown("\"https://q.r\""), ["https://q.r"]);
    }

    #[test]
    fn only_a_plain_web_address_may_be_opened() {
        assert!(safe("https://example.com/x").is_some());
        assert!(safe("http://127.0.0.1:8080").is_some());
        assert!(safe("file:///C:/Windows").is_none());
        assert!(safe("javascript:alert(1)").is_none());
        assert!(safe("https://").is_none());
        assert!(safe("https://a.b/\u{7}").is_none());
        assert!(safe("https://a b").is_none());
        assert!(safe(&format!("https://a.b/{}", "x".repeat(MAX_URL))).is_none());
    }
}
