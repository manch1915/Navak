//! Strings of the switches under the message field, in both languages. They
//! reach the view through [`crate::i18n::Strings::switches`].

/// Strings of the switches.
#[derive(Debug)]
pub struct SwitchStrings {
    /// The row's name for screen readers.
    pub label: &'static str,
    /// The tooltip of the mark of a session on a custom provider;
    /// `{provider}` is its short name.
    pub provider: &'static str,
    /// Switch names, for tooltips and screen readers.
    pub agent: &'static str,
    /// The model switch.
    pub model: &'static str,
    /// The permission mode switch.
    pub mode: &'static str,
    /// The MCP profile switch; also the prefix of its value.
    pub mcp: &'static str,
    /// The agent's own default model.
    pub default_model: &'static str,
    /// The engine has not said which profile.
    pub default_profile: &'static str,
    /// Claude Code.
    pub agent_claude: &'static str,
    /// Codex.
    pub agent_codex: &'static str,
    /// Mode names: plan, default, acceptEdits, auto, bypassPermissions.
    pub modes: [&'static str; 5],
    /// One line about each mode, in the same order.
    pub mode_details: [&'static str; 5],
    /// Names of the Codex presets: read-only, auto, full-access.
    pub codex_modes: [&'static str; 3],
    /// One line about each Codex preset, in the same order.
    pub codex_mode_details: [&'static str; 3],
    /// The Codex full-access preset after its first press.
    pub confirm_codex_dangerous: &'static str,
    /// An MCP profile's servers; `{n}` is their number.
    pub servers: &'static str,
    /// Heading: the models.
    pub heading_models: &'static str,
    /// Heading: the effort levels.
    pub heading_effort: &'static str,
    /// Accounts available for this runtime.
    pub accounts: &'static str,
    /// A model row previews a transfer to the named account.
    pub move_confirm: &'static str,
    /// The session's process must end before a transfer.
    pub move_live: &'static str,
    /// The account is not ready.
    pub account_unavailable: &'static str,
    /// The destination uses a different local transcript folder.
    pub move_handoff: &'static str,
    /// The model list is on its way.
    pub loading: &'static str,
    /// The list could not be read.
    pub failed_list: &'static str,
    /// A model change in a session with messages.
    pub cost_warning: &'static str,
    /// The dangerous mode after its first press.
    pub confirm_dangerous: &'static str,
    /// Keys of an open menu.
    pub menu_keys: &'static str,
    /// The agent switch after the first message.
    pub agent_locked: &'static str,
    /// Greyed: Navak does not run sessions of this agent yet.
    pub blocked_not_runnable: &'static str,
    /// Greyed: the engine cannot move a session to another agent.
    pub blocked_change_unsupported: &'static str,
    /// Greyed: the session's agent cannot take this.
    pub blocked_agent_cannot: &'static str,
    /// Greyed: the agent answered it does not support this.
    pub blocked_refused: &'static str,
    /// Note: from the next start of the session.
    pub note_next_start: &'static str,
    /// Note: the agent did not answer in time.
    pub note_unknown: &'static str,
    /// Note: the agent does not support it.
    pub note_unsupported: &'static str,
    /// Note: the MCP profile applies on waking.
    pub note_on_wake: &'static str,
    /// Note: the agent moved to a mode; `{mode}` is its name.
    pub note_mode_changed: &'static str,
    /// Note: the change failed; `{reason}` follows.
    pub note_failed: &'static str,
    /// Beside the mode in force: the stored `{mode}` waits for the next start.
    pub mode_gap: &'static str,
    /// Beside a mode that may be in force: the process did not confirm the
    /// change; the stored `{mode}` holds surely from the next start.
    pub mode_gap_unsure: &'static str,
    /// Beside the mode: the outbox does not hold this session's commands.
    pub outbox_unguarded: &'static str,
    /// Why, for the tooltip and screen readers.
    pub outbox_unguarded_why: &'static str,
    /// Reasons of a failed change.
    pub reason_busy: &'static str,
    /// No connection.
    pub reason_unavailable: &'static str,
    /// The engine refused the value.
    pub reason_rejected: &'static str,
    /// The session is gone.
    pub reason_not_found: &'static str,
    /// Anything else.
    pub reason_failed: &'static str,
    /// A change is on its way.
    pub applying: &'static str,
}

/// English.
pub const SWITCHES_EN: SwitchStrings = SwitchStrings {
    label: "Session settings",
    provider: "Runs on the custom provider {provider}, not the agent's own sign-in",
    agent: "Agent",
    model: "Model and effort",
    mode: "Permission mode",
    mcp: "MCP",
    default_model: "Default model",
    default_profile: "default",
    agent_claude: "Claude Code",
    agent_codex: "Codex",
    modes: ["Plan", "Ask", "Accept edits", "Auto", "No prompts"],
    mode_details: [
        "Reads and plans, changes nothing",
        "Asks before each tool that changes something",
        "Edits files without asking, asks for commands",
        "The agent decides what needs asking",
        "Runs anything without asking",
    ],
    codex_modes: ["Read only", "Sandbox", "Full access"],
    codex_mode_details: [
        "Reads in the sandbox, asks before any change",
        "Works in the project folder in the sandbox, asks to go beyond it",
        "No sandbox and no questions: the whole computer",
    ],
    confirm_codex_dangerous: "Press again: Codex will run anything, outside the sandbox, without asking",
    servers: "{n} servers",
    heading_models: "Model",
    heading_effort: "Effort",
    accounts: "Accounts",
    move_confirm: "Press again to use {model} on {account}. The next turn sends the conversation to this account.",
    move_live: "Put the session to sleep to change its account",
    account_unavailable: "This account is unavailable",
    move_handoff: "Use Handoff to continue this conversation in another Codex profile",
    loading: "Reading the models…",
    failed_list: "Could not read the list. Close and open again to retry.",
    cost_warning: "A new model reads the whole conversation again without the cache: the next turn costs more.",
    confirm_dangerous: "Press again: the agent will run anything without asking",
    menu_keys: "↑↓ choose · Enter apply · Esc close",
    agent_locked: "The agent is chosen before the first message",
    blocked_not_runnable: "Navak does not run these sessions yet",
    blocked_change_unsupported: "Start a new session for another agent",
    blocked_agent_cannot: "This agent cannot change it",
    blocked_refused: "The agent does not support it",
    note_next_start: "from the next start",
    note_unknown: "no answer from the agent; surely from the next start",
    note_unsupported: "the agent does not support it",
    note_on_wake: "applies when the session wakes",
    note_mode_changed: "the agent moved to {mode}",
    note_failed: "not changed: {reason}",
    mode_gap: "in effect now; {mode} from the next start",
    mode_gap_unsure: "maybe in effect; {mode} surely from the next start",
    outbox_unguarded: "Outbox off for this session",
    outbox_unguarded_why: "Commands of this session that go out (push, deploy, messages) are not held in the Outbox: this Codex cannot be checked in this mode, and the settings allow it to run anyway ([outbox] allow_unguarded_modes). Switch to «Read only» to have them held",
    reason_busy: "another change is under way",
    reason_unavailable: "no connection to the engine",
    reason_rejected: "the engine refused it",
    reason_not_found: "the session is gone",
    reason_failed: "details are in the log",
    applying: "applying…",
};

/// Russian.
pub const SWITCHES_RU: SwitchStrings = SwitchStrings {
    label: "Настройки сессии",
    provider: "Работает через свой провайдер {provider}, а не через основной вход агента",
    agent: "Агент",
    model: "Модель и усилие",
    mode: "Режим разрешений",
    mcp: "MCP",
    default_model: "Модель по умолчанию",
    default_profile: "по умолчанию",
    agent_claude: "Claude Code",
    agent_codex: "Codex",
    modes: [
        "План",
        "Спрашивать",
        "Правки без вопросов",
        "Авто",
        "Без вопросов",
    ],
    mode_details: [
        "Читает и планирует, ничего не меняет",
        "Спрашивает перед каждым инструментом, который что-то меняет",
        "Правит файлы без вопросов, команды — с вопросом",
        "Агент сам решает, о чём спросить",
        "Выполняет всё без вопросов",
    ],
    codex_modes: ["Только чтение", "Песочница", "Полный доступ"],
    codex_mode_details: [
        "Читает в песочнице, спрашивает перед любым изменением",
        "Работает в папке проекта в песочнице, за её пределы — с вопросом",
        "Без песочницы и без вопросов: весь компьютер",
    ],
    confirm_codex_dangerous: "Нажмите ещё раз: Codex будет выполнять всё вне песочницы и без вопросов",
    servers: "серверов: {n}",
    heading_models: "Модель",
    heading_effort: "Усилие",
    accounts: "Аккаунты",
    move_confirm: "Нажмите ещё раз, чтобы выбрать {model} в аккаунте {account}. При следующем сообщении он получит историю разговора.",
    move_live: "Усыпите сессию, чтобы сменить аккаунт",
    account_unavailable: "Аккаунт недоступен",
    move_handoff: "Используйте «Передать сессию», чтобы продолжить в другом профиле Codex",
    loading: "Читаю список моделей…",
    failed_list: "Список не прочитался. Закройте и откройте снова.",
    cost_warning: "Новая модель перечитает весь разговор без кэша: следующий ход дороже.",
    confirm_dangerous: "Нажмите ещё раз: агент будет выполнять всё без вопросов",
    menu_keys: "↑↓ выбор · Enter применить · Esc закрыть",
    agent_locked: "Агент выбирается до первого сообщения",
    blocked_not_runnable: "Navak пока не запускает такие сессии",
    blocked_change_unsupported: "Для другого агента начните новую сессию",
    blocked_agent_cannot: "Этот агент так не умеет",
    blocked_refused: "Агент это не поддерживает",
    note_next_start: "со следующего запуска",
    note_unknown: "агент не ответил; точно — со следующего запуска",
    note_unsupported: "агент это не поддерживает",
    note_on_wake: "применится при пробуждении",
    note_mode_changed: "агент перешёл в режим «{mode}»",
    note_failed: "не сменилось: {reason}",
    mode_gap: "действует сейчас; «{mode}» — со следующего запуска",
    mode_gap_unsure: "возможно, действует; «{mode}» — точно со следующего запуска",
    outbox_unguarded: "«Исходящие» не удерживают эту сессию",
    outbox_unguarded_why: "Команды этой сессии наружу (push, деплой, сообщения) не удерживаются в «Исходящих»: этот Codex в таком режиме не проверить, а настройки разрешают запуск без проверки ([outbox] allow_unguarded_modes). Режим «Только чтение» вернёт удержание",
    reason_busy: "идёт другая смена",
    reason_unavailable: "нет связи с движком",
    reason_rejected: "движок не принял",
    reason_not_found: "сессии больше нет",
    reason_failed: "подробности в журнале",
    applying: "применяю…",
};
