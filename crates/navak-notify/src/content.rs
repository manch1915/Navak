//! Pure construction of the toast payload: text clean-up, truncation, escaping and the
//! replacement tag. Nothing here touches the OS, so it is tested on every platform.

use crate::{DISPLAY_NAME, Kind, Notification};

/// Longest title, in characters, including the ellipsis. The toast shows at most two lines
/// of it, so anything longer is never seen.
pub const MAX_TITLE_CHARS: usize = 120;
/// Longest body, in characters, including the ellipsis. The toast shows about four lines;
/// the Action Center shows more when expanded, so keep a little extra.
pub const MAX_BODY_CHARS: usize = 600;
/// Longest attribution line (the session title), in characters, including the ellipsis.
pub const MAX_ATTRIBUTION_CHARS: usize = 80;
/// Windows rejects toast payloads above 5 KB. With the limits above the worst case (every
/// character escaped to a six-byte entity) stays below this.
pub const MAX_PAYLOAD_BYTES: usize = 5 * 1024;
/// Group shared by all session notifications. Together with a per-session tag it makes a
/// new notification of a session replace the previous one in the Action Center.
pub const GROUP: &str = "sessions";

const ELLIPSIS: char = '\u{2026}';

/// Everything the platform layer needs to show one toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastContent {
    /// Toast XML (`ToastGeneric` template), already escaped.
    pub xml: String,
    /// Replacement tag: equal for all notifications of one session.
    pub tag: String,
    /// Replacement group, see [`GROUP`].
    pub group: &'static str,
}

/// Builds the toast payload for `notification`.
///
/// Text is cleaned of characters XML 1.0 cannot carry, truncated to the limits above on a
/// character boundary with an ellipsis, and escaped. An empty title falls back to the app
/// display name, because Windows drops toasts whose first text line is empty.
pub fn toast_content(notification: &Notification) -> ToastContent {
    let mut title = truncate(&single_line(&notification.title), MAX_TITLE_CHARS);
    if title.is_empty() {
        title = DISPLAY_NAME.to_owned();
    }
    let body = truncate(&multi_line(&notification.body), MAX_BODY_CHARS);
    let attribution = truncate(
        &single_line(&notification.session_title),
        MAX_ATTRIBUTION_CHARS,
    );

    let mut xml = String::with_capacity(256 + title.len() + body.len() + attribution.len());
    xml.push_str(r#"<toast><visual><binding template="ToastGeneric"><text>"#);
    push_escaped(&mut xml, &title);
    xml.push_str("</text>");
    if !body.is_empty() {
        xml.push_str("<text>");
        push_escaped(&mut xml, &body);
        xml.push_str("</text>");
    }
    if !attribution.is_empty() {
        xml.push_str(r#"<text placement="attribution">"#);
        push_escaped(&mut xml, &attribution);
        xml.push_str("</text>");
    }
    xml.push_str("</binding></visual>");
    xml.push_str(audio_element(notification.kind));
    xml.push_str("</toast>");

    ToastContent {
        xml,
        tag: tag_for(&notification.session_key),
        group: GROUP,
    }
}

/// Sound per kind: a question waiting for the user gets the more noticeable chat sound,
/// a failure the reminder chime, and a finished turn stays quiet because it is the most
/// frequent event and the banner alone is enough.
fn audio_element(kind: Kind) -> &'static str {
    match kind {
        Kind::TurnCompleted => r#"<audio silent="true"/>"#,
        Kind::NeedsInput => r#"<audio src="ms-winsoundevent:Notification.IM"/>"#,
        Kind::Failed => r#"<audio src="ms-winsoundevent:Notification.Reminder"/>"#,
    }
}

/// Derives the replacement tag from a session key.
///
/// Windows 10 before the Creators Update limits tags to 16 characters, and session keys can
/// be long paths or titles, so the key is hashed (64-bit FNV-1a, 16 hex digits). FNV is used
/// instead of `DefaultHasher` because the tag must stay the same across engine restarts and
/// Rust releases, otherwise a notification from before a restart would not be replaced.
pub fn tag_for(session_key: &str) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let hash = session_key.bytes().fold(OFFSET, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    });
    format!("{hash:016x}")
}

/// Truncates to at most `max_chars` characters, replacing the cut tail with an ellipsis.
/// Counts Unicode scalar values, so a multi-byte character is never split.
pub fn truncate(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    match text.char_indices().nth(max_chars) {
        None => text.to_owned(),
        Some(_) => {
            // Keep `max_chars - 1` characters so the ellipsis fits inside the limit.
            let cut = text
                .char_indices()
                .nth(max_chars - 1)
                .map_or(text.len(), |(index, _)| index);
            let mut out = text[..cut].trim_end().to_owned();
            out.push(ELLIPSIS);
            out
        }
    }
}

/// Title and attribution are one line: every line break or tab becomes a space.
fn single_line(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| {
            if matches!(c, '\r' | '\n' | '\t') {
                ' '
            } else {
                c
            }
        })
        .filter(|&c| is_xml_char(c))
        .collect();
    flat.trim().to_owned()
}

/// Body keeps line breaks (normalised to `\n`); tabs become spaces.
fn multi_line(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned: String = normalized
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .filter(|&c| c == '\n' || is_xml_char(c))
        .collect();
    cleaned.trim().to_owned()
}

/// Characters XML 1.0 can carry, minus C1 controls: agent output may contain terminal
/// escape sequences, and a single stray control character makes `LoadXml` reject the toast.
fn is_xml_char(c: char) -> bool {
    !(c.is_control() || c == '\u{FFFE}' || c == '\u{FFFF}')
}

/// Escapes text for an XML element. Line breaks become `&#10;` so the payload stays on one
/// line and the break survives parsing regardless of whitespace handling.
fn push_escaped(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' => out.push_str("&#10;"),
            other => out.push(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(title: &str, body: &str, kind: Kind) -> Notification {
        Notification {
            title: title.to_owned(),
            body: body.to_owned(),
            kind,
            session_key: "session-1".to_owned(),
            session_title: "Refactor parser".to_owned(),
        }
    }

    #[test]
    fn content_should_contain_title_body_and_attribution() {
        let content = toast_content(&note("Done", "All tests pass", Kind::TurnCompleted));
        assert_eq!(
            content.xml,
            concat!(
                r#"<toast><visual><binding template="ToastGeneric">"#,
                "<text>Done</text><text>All tests pass</text>",
                r#"<text placement="attribution">Refactor parser</text>"#,
                r#"</binding></visual><audio silent="true"/></toast>"#
            )
        );
    }

    #[test]
    fn content_should_escape_markup_quotes_and_newlines() {
        let content = toast_content(&note(
            "a < b & \"c\" 'd'",
            "x > y\r\nnext line",
            Kind::Failed,
        ));
        assert!(
            content
                .xml
                .contains("<text>a &lt; b &amp; &quot;c&quot; &apos;d&apos;</text>")
        );
        assert!(content.xml.contains("<text>x &gt; y&#10;next line</text>"));
    }

    #[test]
    fn title_should_flatten_line_breaks_to_spaces() {
        let content = toast_content(&note("one\ntwo\r\nthree", "", Kind::NeedsInput));
        assert!(content.xml.contains("<text>one two  three</text>"));
    }

    #[test]
    fn content_should_drop_control_characters() {
        let content = toast_content(&note("ok", "\u{1b}[31mred\u{1b}[0m\u{0}", Kind::Failed));
        assert!(content.xml.contains("<text>[31mred[0m</text>"));
    }

    #[test]
    fn empty_title_should_fall_back_to_display_name() {
        let content = toast_content(&note(" \n ", "body", Kind::TurnCompleted));
        assert!(
            content
                .xml
                .contains(&format!("<text>{DISPLAY_NAME}</text>"))
        );
    }

    #[test]
    fn empty_body_and_attribution_should_be_omitted() {
        let mut n = note("t", "", Kind::TurnCompleted);
        n.session_title.clear();
        let content = toast_content(&n);
        assert_eq!(content.xml.matches("<text").count(), 1);
    }

    #[test]
    fn each_kind_should_pick_its_sound() {
        let sound = |kind| toast_content(&note("t", "b", kind)).xml;
        assert!(sound(Kind::TurnCompleted).contains(r#"<audio silent="true"/>"#));
        assert!(sound(Kind::NeedsInput).contains("Notification.IM"));
        assert!(sound(Kind::Failed).contains("Notification.Reminder"));
    }

    #[test]
    fn truncate_should_keep_short_text_unchanged() {
        assert_eq!(truncate("hello", 5), "hello");
    }

    #[test]
    fn truncate_should_end_with_ellipsis_within_limit() {
        let out = truncate("hello world", 6);
        assert_eq!(out, "hello\u{2026}");
        assert_eq!(out.chars().count(), 6);
    }

    #[test]
    fn truncate_should_cut_on_char_boundary_for_multibyte_text() {
        // Cyrillic and emoji are multi-byte in UTF-8; slicing by bytes would panic.
        let out = truncate("привет мир 😀😀😀", 12);
        // 11 characters are kept, then the trailing space is trimmed before the ellipsis.
        assert_eq!(out, "привет мир\u{2026}");
    }

    #[test]
    fn truncate_should_return_empty_for_zero_limit() {
        assert_eq!(truncate("abc", 0), "");
    }

    #[test]
    fn long_body_should_be_truncated_to_limit() {
        let content = toast_content(&note("t", &"x".repeat(5000), Kind::TurnCompleted));
        let body = format!("<text>{}\u{2026}</text>", "x".repeat(MAX_BODY_CHARS - 1));
        assert!(content.xml.contains(&body));
    }

    #[test]
    fn worst_case_payload_should_fit_platform_limit() {
        let worst = "\"".repeat(10_000);
        let mut n = note(&worst, &worst, Kind::NeedsInput);
        n.session_title = worst;
        let content = toast_content(&n);
        assert!(
            content.xml.len() < MAX_PAYLOAD_BYTES,
            "{} bytes",
            content.xml.len()
        );
    }

    #[test]
    fn tag_should_be_stable_for_the_same_session() {
        assert_eq!(tag_for("C:\\work\\repo#1"), tag_for("C:\\work\\repo#1"));
    }

    #[test]
    fn tag_should_differ_between_sessions() {
        assert_ne!(tag_for("session-1"), tag_for("session-2"));
    }

    #[test]
    fn tag_should_be_sixteen_hex_digits() {
        let tag = tag_for(&"very long session key ".repeat(20));
        assert_eq!(tag.len(), 16);
        assert!(tag.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn tag_should_match_known_fnv1a_value() {
        // Reference value of 64-bit FNV-1a for "a"; pins the hash so tags survive refactors.
        assert_eq!(tag_for("a"), "af63dc4c8601ec8c");
    }

    #[test]
    fn notifications_of_one_session_should_share_tag_and_group() {
        let first = toast_content(&note("1", "a", Kind::TurnCompleted));
        let second = toast_content(&note("2", "b", Kind::Failed));
        assert_eq!((first.tag, first.group), (second.tag, second.group));
    }
}
