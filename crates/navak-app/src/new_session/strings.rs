//! Strings of a new session (the agent and folder lists of the palette)
//! and of what the feed says about a session's agent: the full-access mark
//! of a Codex session and the hint when Codex's sandbox is not set up. They
//! reach the views through [`crate::i18n::Strings::agents`].

/// The command the sandbox hint names; the user runs it, Navak never does.
pub const SANDBOX_COMMAND: &str = "codex";

/// Strings of a new session and of the agent's marks.
#[derive(Debug)]
pub struct AgentStrings {
    /// The palette's field while choosing the agent.
    pub choose_agent: &'static str,
    /// The palette's field while choosing the folder; `{agent}` is its name.
    pub choose_folder: &'static str,
    /// The palette's field after a creation failed; `{reason}` follows.
    pub create_failed: &'static str,
    /// The palette's field after a creation got no answer and the list
    /// does not show the session.
    pub create_unknown: &'static str,
    /// The palette's field while the session is being created; `{agent}`
    /// is its agent's name.
    pub creating: &'static str,
    /// The palette's field while the list is checked for a session whose
    /// creation got no answer.
    pub verifying: &'static str,
    /// The palette's field while choosing the provider; `{agent}` is the
    /// agent's name.
    pub choose_provider: &'static str,
    /// The row of the agent's own sign-in.
    pub own_sign_in: &'static str,
    /// The detail of the own sign-in's row.
    pub own_sign_in_detail: &'static str,
    /// The detail of a custom provider's row.
    pub custom_provider_detail: &'static str,
    /// Added to a row's detail when it is the default for new sessions.
    pub default_mark: &'static str,
    /// Search words of the provider rows.
    pub words_provider: &'static str,
    /// Heading of the agent list.
    pub heading_agents: &'static str,
    /// Heading of the folder list.
    pub heading_folders: &'static str,
    /// An agent's row while the engine is asked.
    pub checking: &'static str,
    /// An agent whose CLI was found: it can start a session.
    pub ready: &'static str,
    /// The engine did not find the agent's CLI.
    pub not_found: &'static str,
    /// The agent's CLI did not start.
    pub not_started: &'static str,
    /// The path to the agent's CLI set in the engine's settings leads nowhere.
    pub path_missing: &'static str,
    /// The engine does not run sessions of this agent.
    pub not_run: &'static str,
    /// The CLI is there but not signed in.
    pub signed_out: &'static str,
    /// Search words of Claude Code's row.
    pub words_claude: &'static str,
    /// Search words of Codex's row.
    pub words_codex: &'static str,
    /// The header's mark of a Codex session in full access.
    pub full_access: &'static str,
    /// The header's mark of a session of another agent in a mode that lets
    /// it do anything without asking (Claude Code's `bypassPermissions`).
    pub no_questions: &'static str,
    /// The header's mark of a Codex session whose mode is not read yet, or
    /// could not be: it may run in full access.
    pub access_unknown: &'static str,
    /// The feed's notice when Codex's sandbox is not set up.
    pub sandbox_title: &'static str,
    /// Sandbox readiness of the isolated profile used by a Responses provider.
    pub responses_sandbox_title: &'static str,
    /// The link that shows how to set it up.
    pub sandbox_link: &'static str,
    /// The link once the steps show: hides them.
    pub sandbox_hide: &'static str,
    /// The steps, before the command.
    pub sandbox_steps: &'static str,
    /// After the command: what then, and the way without the sandbox.
    pub sandbox_after: &'static str,
    /// The agent list's row for an agent that speaks ACP.
    pub acp_row: &'static str,
    /// Its detail.
    pub acp_row_detail: &'static str,
    /// The palette's field while the command is typed.
    pub acp_prompt: &'static str,
    /// The row that checks the command typed.
    pub acp_check: &'static str,
    /// Its detail before a check.
    pub acp_check_detail: &'static str,
    /// The row while the command is checked or added.
    pub acp_checking: &'static str,
    /// The row after a check; `{agent}` is its name and version.
    pub acp_add: &'static str,
    /// Hint: the agent reads pictures.
    pub acp_images: &'static str,
    /// Hint: it does not.
    pub acp_no_images: &'static str,
    /// Hint: it continues a conversation after its process ends.
    pub acp_resume: &'static str,
    /// Hint: it does not.
    pub acp_no_resume: &'static str,
    /// The row after a failed check or addition.
    pub acp_failed: &'static str,
    /// The detail of an added agent's row.
    pub acp_added_detail: &'static str,
    /// Before «Add»: the agent may run commands the outbox never sees.
    pub acp_unguarded: &'static str,
    /// «Add» of such an agent; {agent} is its name and version.
    pub acp_add_unguarded: &'static str,
}

/// English.
pub const AGENTS_EN: AgentStrings = AgentStrings {
    choose_agent: "Agent of the new session",
    choose_folder: "Project folder for the new {agent} session",
    create_failed: "The session was not created: {reason}. Choose the folder again",
    create_unknown: "No answer came, and the list does not show the session. Choose the folder again",
    creating: "Creating the {agent} session…",
    verifying: "No answer about the new session: looking for it in the list…",
    choose_provider: "Provider and model for the new {agent} session",
    own_sign_in: "Own sign-in",
    own_sign_in_detail: "the agent's own account",
    custom_provider_detail: "custom provider",
    default_mark: "default",
    words_provider: "provider model",
    heading_agents: "Agent",
    heading_folders: "Project folder",
    checking: "checking…",
    ready: "found on this computer",
    not_found: "not found on this computer",
    not_started: "found, but does not start",
    path_missing: "not at the path set in the engine settings",
    not_run: "Navak does not run these sessions",
    signed_out: "not signed in: Settings → Providers → Sign in",
    words_claude: "claude code anthropic",
    words_codex: "codex openai",
    full_access: "Full access: no sandbox",
    no_questions: "No questions: the agent runs anything",
    access_unknown: "Mode unknown: may be full access",
    sandbox_title: "Codex's Windows sandbox is not set up, so the session did not start.",
    responses_sandbox_title: "Set up the Windows sandbox for this session’s Codex profile, then retry.",
    sandbox_link: "How to set it up",
    sandbox_hide: "Hide the steps",
    sandbox_steps: "Open a terminal in the project folder and run this command; Codex offers to set up its sandbox:",
    sandbox_after: "Then send the message again. Or choose the Full access mode: it runs without the sandbox.",
    acp_row: "Other agent (ACP)…",
    acp_row_detail: "any agent that speaks ACP: OpenCode, Gemini CLI",
    acp_prompt: "Command that starts the agent, e.g. opencode acp",
    acp_check: "Check the command",
    acp_check_detail: "Navak starts it once and asks what it can do",
    acp_checking: "Checking the command…",
    acp_add: "Add {agent}",
    acp_images: "reads pictures",
    acp_no_images: "no pictures",
    acp_resume: "continues a conversation later",
    acp_no_resume: "a new conversation each start",
    acp_failed: "The command did not answer as an ACP agent. Fix it and check again",
    acp_added_detail: "ACP agent",
    acp_unguarded: "Warning: it may run commands without asking, past the outbox. Only what it asks about is checked",
    acp_add_unguarded: "Add {agent} anyway: it may run commands unchecked",
};

/// Russian.
pub const AGENTS_RU: AgentStrings = AgentStrings {
    choose_agent: "Агент новой сессии",
    choose_folder: "Папка проекта для новой сессии {agent}",
    create_failed: "Сессия не создалась: {reason}. Выберите папку снова",
    create_unknown: "Ответа не было, и в списке сессии нет. Выберите папку снова",
    creating: "Создаю сессию {agent}…",
    verifying: "Ответа о новой сессии нет: ищу её в списке…",
    choose_provider: "Провайдер и модель для новой сессии {agent}",
    own_sign_in: "Основной вход",
    own_sign_in_detail: "собственная учётная запись агента",
    custom_provider_detail: "свой провайдер",
    default_mark: "по умолчанию",
    words_provider: "провайдер модель provider model",
    heading_agents: "Агент",
    heading_folders: "Папка проекта",
    checking: "проверяю…",
    ready: "найден на этом компьютере",
    not_found: "не найден на этом компьютере",
    not_started: "найден, но не запускается",
    path_missing: "нет по пути из настроек движка",
    not_run: "Navak не запускает такие сессии",
    signed_out: "нет входа: Настройки → Провайдеры → Войти",
    words_claude: "claude code anthropic клод",
    words_codex: "codex openai кодекс",
    full_access: "Полный доступ: без песочницы",
    no_questions: "Без вопросов: агент выполняет всё",
    access_unknown: "Режим неизвестен: возможно, полный доступ",
    sandbox_title: "Песочница Codex для Windows не настроена, поэтому сессия не запустилась.",
    responses_sandbox_title: "Настройте песочницу Windows для профиля этой сессии Codex и повторите запуск.",
    sandbox_link: "Как настроить",
    sandbox_hide: "Скрыть шаги",
    sandbox_steps: "Откройте терминал в папке проекта и выполните команду — Codex предложит настроить песочницу:",
    sandbox_after: "Потом отправьте сообщение снова. Или выберите режим «Полный доступ»: он работает без песочницы.",
    acp_row: "Другой агент (ACP)…",
    acp_row_detail: "любой агент с протоколом ACP: OpenCode, Gemini CLI",
    acp_prompt: "Команда запуска агента, например opencode acp",
    acp_check: "Проверить команду",
    acp_check_detail: "Navak запустит её один раз и спросит, что агент умеет",
    acp_checking: "Проверяю команду…",
    acp_add: "Добавить {agent}",
    acp_images: "читает картинки",
    acp_no_images: "без картинок",
    acp_resume: "продолжает разговор позже",
    acp_no_resume: "каждый запуск — новый разговор",
    acp_failed: "Команда не ответила как агент ACP. Исправьте её и проверьте снова",
    acp_added_detail: "агент ACP",
    acp_unguarded: "Внимание: агент может выполнять команды без вопроса, мимо «Исходящих». Проверяется только то, о чём он спрашивает",
    acp_add_unguarded: "Всё равно добавить {agent}: команды могут идти без проверки",
};
