//! Key hints of the panels beside the feed, as caps and words, in both
//! languages. They reach the views through
//! [`crate::i18n::Strings::panel_frame`].

use super::Hint;

/// Key hints and the few captions the panels' new look adds.
#[derive(Debug)]
pub struct PanelFrameStrings {
    /// Keys of the MCP panel.
    pub mcp_keys: &'static [Hint],
    /// Keys of the resources panel.
    pub res_keys: &'static [Hint],
    /// Keys of a confirmation (kill a session, stop a busy server).
    pub confirm_keys: &'static [Hint],
    /// Keys of the file tree.
    pub files_tree_keys: &'static [Hint],
    /// Keys of the file viewer.
    pub files_viewer_keys: &'static [Hint],
    /// Keys of the rules' list.
    pub rules_keys: &'static [Hint],
    /// Keys of the check of a command.
    pub rules_check_keys: &'static [Hint],
    /// Keys of the card of a rule.
    pub rules_form_keys: &'static [Hint],
    /// Caption of the MCP servers' list.
    pub mcp_servers: &'static str,
    /// Caption of the Codex block.
    pub mcp_processes: &'static str,
    /// Caption of the resources' table.
    pub res_table: &'static str,
    /// Caption of the highlighted session's actions.
    pub res_session: &'static str,
    /// Caption of the rule under the cursor.
    pub rules_selected: &'static str,
}

/// English.
pub const PANEL_FRAME_EN: PanelFrameStrings = PanelFrameStrings {
    mcp_keys: &[
        ("↑↓", "server"),
        ("Enter", "journal"),
        ("R", "restart"),
        ("S", "stop"),
        ("L", "release"),
        ("Esc", "close"),
    ],
    res_keys: &[
        ("↑↓", "row"),
        ("→←", "open"),
        ("Z", "sleep"),
        ("Del", "kill"),
        ("O", "order"),
        ("Esc", "close"),
    ],
    confirm_keys: &[
        ("Tab", "other button"),
        ("Enter", "choose"),
        ("Esc", "cancel"),
    ],
    files_tree_keys: &[
        ("↑↓", "move"),
        ("→", "open"),
        ("←", "close"),
        ("Enter", "file"),
        ("a–z", "search"),
        ("F5", "read again"),
        ("Ctrl+Enter", "external editor"),
        ("Shift+Alt+R", "Explorer"),
    ],
    files_viewer_keys: &[
        ("↑↓", "lines"),
        ("PgUp PgDn", "pages"),
        ("Esc", "back"),
        ("Ctrl+Enter", "external editor"),
        ("Shift+Alt+R", "Explorer"),
    ],
    rules_keys: &[
        ("↑↓", "move"),
        ("N", "new"),
        ("E", "change"),
        ("Del ×2", "delete"),
        ("C", "check"),
        ("Esc", "close"),
    ],
    rules_check_keys: &[
        ("Enter", "check"),
        ("Alt+G", "agent"),
        ("Tab", "next field"),
        ("Esc", "back to the list"),
    ],
    rules_form_keys: &[
        ("Ctrl+Enter", "save"),
        ("Tab", "next field"),
        ("Esc", "leave"),
    ],
    mcp_servers: "Servers",
    mcp_processes: "Codex",
    res_table: "Processes",
    res_session: "Session",
    rules_selected: "Rule",
};

/// Russian.
pub const PANEL_FRAME_RU: PanelFrameStrings = PanelFrameStrings {
    mcp_keys: &[
        ("↑↓", "сервер"),
        ("Enter", "журнал"),
        ("R", "перезапустить"),
        ("S", "остановить"),
        ("L", "освободить"),
        ("Esc", "закрыть"),
    ],
    res_keys: &[
        ("↑↓", "строка"),
        ("→←", "раскрыть"),
        ("Z", "усыпить"),
        ("Del", "убить"),
        ("O", "порядок"),
        ("Esc", "закрыть"),
    ],
    confirm_keys: &[
        ("Tab", "другая кнопка"),
        ("Enter", "выбрать"),
        ("Esc", "отмена"),
    ],
    files_tree_keys: &[
        ("↑↓", "строки"),
        ("→", "открыть"),
        ("←", "закрыть"),
        ("Enter", "файл"),
        ("а–я", "поиск"),
        ("F5", "перечитать"),
        ("Ctrl+Enter", "внешний редактор"),
        ("Shift+Alt+R", "проводник"),
    ],
    files_viewer_keys: &[
        ("↑↓", "строки"),
        ("PgUp PgDn", "страницы"),
        ("Esc", "назад"),
        ("Ctrl+Enter", "внешний редактор"),
        ("Shift+Alt+R", "проводник"),
    ],
    rules_keys: &[
        ("↑↓", "выбор"),
        ("N", "новое"),
        ("E", "изменить"),
        ("Del ×2", "удалить"),
        ("C", "проверка"),
        ("Esc", "закрыть"),
    ],
    rules_check_keys: &[
        ("Enter", "проверить"),
        ("Alt+G", "агент"),
        ("Tab", "следующее поле"),
        ("Esc", "к списку"),
    ],
    rules_form_keys: &[
        ("Ctrl+Enter", "сохранить"),
        ("Tab", "следующее поле"),
        ("Esc", "выйти"),
    ],
    mcp_servers: "Серверы",
    mcp_processes: "Codex",
    res_table: "Процессы",
    res_session: "Сессия",
    rules_selected: "Правило",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_give_every_hint_keys_and_words() {
        for s in [&PANEL_FRAME_EN, &PANEL_FRAME_RU] {
            for list in [
                s.mcp_keys,
                s.res_keys,
                s.confirm_keys,
                s.files_tree_keys,
                s.files_viewer_keys,
                s.rules_keys,
                s.rules_check_keys,
                s.rules_form_keys,
            ] {
                assert!(!list.is_empty());
                assert!(list.iter().all(|(k, w)| !k.is_empty() && !w.is_empty()));
            }
        }
        // The same keys in both languages, in the same order, except the
        // letters of the quick search, which are the language's own.
        let pairs = [
            (PANEL_FRAME_EN.mcp_keys, PANEL_FRAME_RU.mcp_keys),
            (PANEL_FRAME_EN.res_keys, PANEL_FRAME_RU.res_keys),
            (PANEL_FRAME_EN.rules_keys, PANEL_FRAME_RU.rules_keys),
            (
                PANEL_FRAME_EN.rules_form_keys,
                PANEL_FRAME_RU.rules_form_keys,
            ),
            (
                PANEL_FRAME_EN.files_viewer_keys,
                PANEL_FRAME_RU.files_viewer_keys,
            ),
        ];
        for (en, ru) in pairs {
            let en: Vec<_> = en.iter().map(|(k, _)| *k).collect();
            let ru: Vec<_> = ru.iter().map(|(k, _)| *k).collect();
            assert_eq!(en, ru);
        }
    }
}
