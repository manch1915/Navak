//! Strings of the session list's overview, in both languages. They reach
//! the panel through [`crate::i18n::Strings::sidebar`].

/// Strings of the session list's overview.
#[derive(Debug)]
pub struct SidebarStrings {
    /// Group on top: sessions that wait for the user or failed.
    pub group_attention: &'static str,
    /// Group on top: sessions that start or run a turn.
    pub group_running: &'static str,
    /// The heading over every project.
    pub group_projects: &'static str,
    /// The group at the bottom with the folders the engine marked as noise
    /// (temporary, deleted, scratch).
    pub group_hidden: &'static str,
    /// State word: the session waits for the user.
    pub state_waiting: &'static str,
    /// State word: a turn runs.
    pub state_working: &'static str,
    /// State word: the session's process is starting.
    pub state_starting: &'static str,
    /// State word: the last start or turn failed.
    pub state_failed: &'static str,
    /// A project's row that lists its other quiet sessions; `{n}` is how
    /// many.
    pub more: &'static str,
    /// The search field, while empty.
    pub search: &'static str,
    /// The key that focuses the search field, on its cap.
    pub search_key: &'static str,
    /// Tooltip of the button that picks what the list shows.
    pub filter: &'static str,
    /// That button's menu: the overview.
    pub show_overview: &'static str,
    /// That button's menu: grouped by state.
    pub show_states: &'static str,
    /// That button's menu: grouped by project.
    pub show_projects: &'static str,
    /// That button's menu: the archive; `{n}` is how many sessions it holds.
    pub show_archive: &'static str,
    /// That button's menu: list the hidden folders too (a switch).
    pub show_hidden: &'static str,
    /// Footer: start a new session.
    pub new_session: &'static str,
    /// The key that starts a new session, on its cap.
    pub new_session_key: &'static str,
    /// Footer: the settings button's tooltip.
    pub settings: &'static str,
    /// Over the list in the archive: what is shown.
    pub archive_title: &'static str,
    /// Next to it: back to the active sessions.
    pub archive_back: &'static str,
    /// Tooltip of a folded project's sign: sessions waiting; `{n}`.
    pub sign_waiting: &'static str,
    /// Tooltip of a folded project's sign: a session failed.
    pub sign_failed: &'static str,
    /// Tooltip of a folded project's sign: sessions running; `{n}`.
    pub sign_working: &'static str,
    /// A failed session's line: the agent's process exited; `{code}` is
    /// its exit code.
    pub failed_exited: &'static str,
    /// The same, when the exit code is not known.
    pub failed_exited_plain: &'static str,
    /// A failed session's line: the agent stopped answering and was stopped.
    pub failed_hung: &'static str,
    /// A failed session's line: it stopped inside Navak itself.
    pub failed_lost: &'static str,
    /// A failed session's line: the agent's CLI is not on this machine.
    pub failed_not_found: &'static str,
    /// An asleep session's line: its processes were stopped on request.
    pub slept_killed: &'static str,
}

/// English.
pub const SIDEBAR_EN: SidebarStrings = SidebarStrings {
    group_attention: "Needs attention",
    group_running: "In progress",
    group_projects: "Projects",
    group_hidden: "Hidden folders",
    state_waiting: "Waiting",
    state_working: "Working",
    state_starting: "Starting",
    state_failed: "Failed",
    more: "{n} more",
    search: "Search",
    search_key: "Ctrl F",
    filter: "What the list shows",
    show_overview: "Overview",
    show_states: "By state",
    show_projects: "By project",
    show_archive: "Archive ({n})",
    show_hidden: "Show hidden folders",
    new_session: "New session",
    new_session_key: "Ctrl N",
    settings: "Settings (Ctrl+,)",
    archive_title: "Archive",
    archive_back: "Back",
    sign_waiting: "Waiting for you: {n}",
    sign_failed: "A session failed",
    sign_working: "Working: {n}",
    failed_exited: "The agent's process exited unexpectedly (code {code})",
    failed_exited_plain: "The agent's process exited unexpectedly",
    failed_hung: "The agent stopped answering; its process was stopped",
    failed_lost: "The session stopped inside Navak; send again to retry",
    failed_not_found: "The agent's CLI was not found on this computer",
    slept_killed: "Stopped on request; the next message starts it again",
};

/// Russian.
pub const SIDEBAR_RU: SidebarStrings = SidebarStrings {
    group_attention: "Требуют внимания",
    group_running: "В работе",
    group_projects: "Проекты",
    group_hidden: "Скрытые папки",
    state_waiting: "Ждёт ответа",
    state_working: "Работает",
    state_starting: "Запуск",
    state_failed: "Ошибка",
    more: "Ещё {n}",
    search: "Поиск",
    search_key: "Ctrl F",
    filter: "Что показывать",
    show_overview: "Обзор",
    show_states: "По состоянию",
    show_projects: "По проектам",
    show_archive: "Архив ({n})",
    show_hidden: "Показать скрытые папки",
    new_session: "Новая сессия",
    new_session_key: "Ctrl N",
    settings: "Настройки (Ctrl+,)",
    archive_title: "Архив",
    archive_back: "Назад",
    sign_waiting: "Ждут ответа: {n}",
    sign_failed: "Есть ошибка",
    sign_working: "Работают: {n}",
    failed_exited: "Процесс агента неожиданно завершился (код {code})",
    failed_exited_plain: "Процесс агента неожиданно завершился",
    failed_hung: "Агент перестал отвечать, его процесс остановлен",
    failed_lost: "Сессия остановилась внутри Navak; отправьте ещё раз",
    failed_not_found: "CLI агента не найден на этом компьютере",
    slept_killed: "Остановлена по просьбе; следующее сообщение запустит её снова",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counted_strings_keep_their_placeholder() {
        for strings in [SIDEBAR_EN, SIDEBAR_RU] {
            for text in [
                strings.more,
                strings.show_archive,
                strings.sign_waiting,
                strings.sign_working,
            ] {
                assert!(text.contains("{n}"), "{text}");
            }
        }
    }
}
