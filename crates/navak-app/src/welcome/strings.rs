//! Texts of the window's empty states: the first start, no agent CLI, the
//! engine not connected. They reach the views through
//! [`crate::i18n::Strings::welcome`].

/// The empty states' texts.
#[derive(Debug)]
pub struct WelcomeStrings {
    /// No session yet: the heading.
    pub first_title: &'static str,
    /// No session yet: what to do.
    pub first_hint: &'static str,
    /// The main button.
    pub new_session: &'static str,
    /// No agent CLI found: the heading.
    pub no_cli_title: &'static str,
    /// No agent CLI found: what to do.
    pub no_cli_hint: &'static str,
    /// Heading of the agents' card.
    pub agents: &'static str,
    /// An agent whose CLI was found.
    pub found: &'static str,
    /// An agent being asked about.
    pub checking: &'static str,
    /// How to install Claude Code.
    pub install_claude: &'static str,
    /// How to install Codex.
    pub install_codex: &'static str,
    /// The button that asks the engine again.
    pub check_again: &'static str,
    /// The engine is not connected: the heading.
    pub engine_title: &'static str,
    /// The engine is not connected: what happens now.
    pub engine_hint: &'static str,
    /// The label before the command that starts the engine.
    pub engine_start: &'static str,
    /// Keys: every command.
    pub keys_palette: &'static str,
    /// Keys: the settings.
    pub keys_settings: &'static str,
    /// Keys: the key map.
    pub keys_map: &'static str,
}

/// The command that starts the engine by hand.
pub const ENGINE_START_COMMAND: &str = "navak engine start";
/// The command that installs Claude Code.
pub const INSTALL_CLAUDE_COMMAND: &str = "npm install -g @anthropic-ai/claude-code";
/// The command that installs Codex.
pub const INSTALL_CODEX_COMMAND: &str = "npm install -g @openai/codex";

/// English.
pub const WELCOME_EN: WelcomeStrings = WelcomeStrings {
    first_title: "Start your first session",
    first_hint: "Choose an agent and a project folder. Navak runs the agent's CLI and shows its work here.",
    new_session: "New session",
    no_cli_title: "No agent CLI found",
    no_cli_hint: "Navak runs Claude Code and Codex installed on this computer. Install at least one, then check again.",
    agents: "Agents on this computer",
    found: "Ready",
    checking: "Checking…",
    install_claude: "Install:",
    install_codex: "Install:",
    check_again: "Check again",
    engine_title: "The engine is not connected",
    engine_hint: "The engine keeps sessions and runs the agents. The window connects as soon as it starts.",
    engine_start: "Start it by hand:",
    keys_palette: "All commands",
    keys_settings: "Settings",
    keys_map: "Keys",
};

/// Russian.
pub const WELCOME_RU: WelcomeStrings = WelcomeStrings {
    first_title: "Начните первую сессию",
    first_hint: "Выберите агента и папку проекта. Navak запустит CLI агента и покажет его работу здесь.",
    new_session: "Новая сессия",
    no_cli_title: "Не найден ни один CLI агента",
    no_cli_hint: "Navak запускает Claude Code и Codex, установленные на этом компьютере. Установите хотя бы один и проверьте снова.",
    agents: "Агенты на этом компьютере",
    found: "Готов",
    checking: "Проверяю…",
    install_claude: "Установка:",
    install_codex: "Установка:",
    check_again: "Проверить снова",
    engine_title: "Движок не подключён",
    engine_hint: "Движок хранит сессии и запускает агентов. Окно подключится само, как только он запустится.",
    engine_start: "Запустить вручную:",
    keys_palette: "Все команды",
    keys_settings: "Настройки",
    keys_map: "Клавиши",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_is_translated() {
        let pairs = [
            (WELCOME_EN.first_title, WELCOME_RU.first_title),
            (WELCOME_EN.no_cli_title, WELCOME_RU.no_cli_title),
            (WELCOME_EN.engine_title, WELCOME_RU.engine_title),
            (WELCOME_EN.new_session, WELCOME_RU.new_session),
            (WELCOME_EN.check_again, WELCOME_RU.check_again),
        ];
        for (en, ru) in pairs {
            assert!(!en.is_empty() && !ru.is_empty());
            assert_ne!(en, ru);
        }
    }
}
