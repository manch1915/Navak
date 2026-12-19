//! Display titles derived from the first message.

/// Titles longer than this are cut, in characters. Same as the history index.
const TITLE_MAX_CHARS: usize = 80;

/// A one-line title from a message: its first non-blank line, trimmed, its secrets
/// masked by the process's [`navak_core::event::set_text_mask`], cut to
/// [`TITLE_MAX_CHARS`] characters with an ellipsis. `None` for a blank message.
pub(crate) fn derive_title(message: &str) -> Option<String> {
    derive_title_with(
        message,
        navak_core::event::text_mask().as_deref(),
        navak_core::event::cut_guard().as_deref(),
    )
}

/// [`derive_title`] with `mask` and `guard` instead of the process's.
pub(crate) fn derive_title_with(
    message: &str,
    mask: Option<&navak_core::event::TextMask>,
    guard: Option<&navak_core::event::CutGuard>,
) -> Option<String> {
    let line = message.lines().map(str::trim).find(|l| !l.is_empty())?;
    // Masked before anything else: a title is stored and shown in places (the sidebar,
    // headers, toasts) that do not mask on their own.
    let masked = mask.map(|mask| mask(line));
    let line = masked.as_deref().unwrap_or(line);
    // Collapse inner runs of whitespace (tabs, double spaces) to one space.
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= TITLE_MAX_CHARS {
        return Some(line);
    }
    let end = line
        .char_indices()
        .nth(TITLE_MAX_CHARS - 1)
        .map_or(line.len(), |(at, _)| at);
    // Never inside a secret value the process knows: a piece of one is found by nothing.
    let mut end = navak_core::event::guarded_end_with(&line, end, guard);
    // Nor inside a label (`‹secret: …›`): half a label reads as text.
    if let Some(open) = line.get(..end).and_then(|kept| kept.rfind('\u{2039}'))
        && !line.get(open..end).unwrap_or_default().contains('\u{203A}')
    {
        end = open;
    }
    let mut cut = line.get(..end).unwrap_or_default().to_owned();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    Some(cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_title_should_take_the_first_non_blank_line() {
        assert_eq!(
            derive_title("\n  \n  Fix the\tlogin  bug \nmore").as_deref(),
            Some("Fix the login bug")
        );
    }

    #[test]
    fn derive_title_should_cut_long_lines_with_an_ellipsis() {
        let title = derive_title(&"word ".repeat(40)).unwrap_or_default();

        assert!(title.chars().count() <= TITLE_MAX_CHARS && title.ends_with('…'));
    }

    /// Names every place of a made-up value, as the engine's guard names its known ones.
    fn guard(text: &str) -> Vec<std::ops::Range<usize>> {
        let value = "zz-made-up-known-value-for-title-0001";
        text.match_indices(value)
            .map(|(at, v)| at..at + v.len())
            .collect()
    }

    #[test]
    fn a_long_line_should_not_be_cut_inside_a_value_the_guard_names() {
        let value = "zz-made-up-known-value-for-title-0001";
        let line = format!("{} {value} tail", "word ".repeat(TITLE_MAX_CHARS / 5 - 2));

        let title = derive_title_with(&line, None, Some(&guard)).unwrap_or_default();

        assert!(!title.contains("zz-made"), "{title}");
        assert!(title.ends_with('…'), "{title}");
    }

    #[test]
    fn a_title_should_be_masked_and_never_cut_inside_a_label() {
        let value = "zz-made-up-known-value-for-title-0001";
        let mask = move |text: &str| text.replace(value, "‹secret: known-secret›");
        let short = derive_title_with(&format!("deploy with {value} now"), Some(&mask), None);
        assert_eq!(
            short.as_deref(),
            Some("deploy with ‹secret: known-secret› now")
        );
        // The label straddles the cut: it goes whole.
        let long = format!("{} {value} tail", "word ".repeat(TITLE_MAX_CHARS / 5 - 2));
        let title = derive_title_with(&long, Some(&mask), None).unwrap_or_default();
        assert!(!title.contains(value) && !title.contains('‹'), "{title}");
        assert!(title.ends_with('…'), "{title}");
    }

    #[test]
    fn derive_title_should_be_none_for_a_blank_message() {
        assert_eq!(derive_title(" \n\t"), None);
    }
}
