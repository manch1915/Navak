//! Texts of the window's title bar.

/// The title bar's texts.
#[derive(Debug)]
pub struct TitleBarStrings {
    /// Shown instead of a session title while no session is open.
    pub no_session: &'static str,
    /// The toggle of the files panel.
    pub files: &'static str,
    /// The toggle of the terminal panel.
    pub terminal: &'static str,
    /// The toggle of the right-hand panel.
    pub side_panel: &'static str,
}

/// English.
pub const TITLE_BAR_EN: TitleBarStrings = TitleBarStrings {
    no_session: "No session open",
    files: "Files",
    terminal: "Terminal",
    side_panel: "Side panel",
};

/// Russian.
pub const TITLE_BAR_RU: TitleBarStrings = TitleBarStrings {
    no_session: "Сессия не открыта",
    files: "Файлы",
    terminal: "Терминал",
    side_panel: "Правая панель",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_is_translated() {
        let pairs = [
            (TITLE_BAR_EN.no_session, TITLE_BAR_RU.no_session),
            (TITLE_BAR_EN.files, TITLE_BAR_RU.files),
            (TITLE_BAR_EN.terminal, TITLE_BAR_RU.terminal),
            (TITLE_BAR_EN.side_panel, TITLE_BAR_RU.side_panel),
        ];
        for (en, ru) in pairs {
            assert!(!en.is_empty() && !ru.is_empty());
            assert_ne!(en, ru);
        }
    }
}
