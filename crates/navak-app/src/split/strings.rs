//! Strings of the split window in both languages; they reach the views
//! through [`crate::i18n::Strings::split`].

/// Strings of the split window.
#[derive(Debug)]
pub struct SplitStrings {
    /// The session row's menu: open the session in a pane beside.
    pub open_beside: &'static str,
    /// Notice: four panes stand already.
    pub full: &'static str,
    /// A pane's name for screen readers and the palette; `{n}` is its
    /// number.
    pub pane: &'static str,
}

/// English.
pub const SPLIT_EN: SplitStrings = SplitStrings {
    open_beside: "Open beside",
    full: "Four sessions are open side by side. Close a pane (Ctrl+W) to open another.",
    pane: "Pane {n}",
};

/// Russian.
pub const SPLIT_RU: SplitStrings = SplitStrings {
    open_beside: "Открыть рядом",
    full: "Рядом уже открыты четыре сессии. Закройте панель (Ctrl+W), чтобы открыть ещё одну.",
    pane: "Панель {n}",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_string_is_there_in_both_languages() {
        for strings in [&SPLIT_EN, &SPLIT_RU] {
            for text in [strings.open_beside, strings.full] {
                assert!(!text.is_empty());
            }
            assert!(strings.pane.contains("{n}"));
        }
    }
}
