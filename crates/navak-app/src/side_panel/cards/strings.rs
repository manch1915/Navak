//! Strings of the overview cards and the rail, in both languages. They
//! reach the views through [`crate::side_panel::strings::PanelStrings::cards`].

/// Strings of the cards.
#[derive(Debug)]
pub struct CardStrings {
    /// The overview's name for screen readers.
    pub label: &'static str,
    /// Tooltip of the button that opens the project's folder.
    pub open_folder: &'static str,
    /// The project before the engine named it.
    pub no_project: &'static str,
    /// Caption: the changes.
    pub changes: &'static str,
    /// No change in the working tree.
    pub no_changes: &'static str,
    /// The diff is being read.
    pub reading: &'static str,
    /// The diff could not be read (not a git folder, an older engine).
    pub changes_failed: &'static str,
    /// More files than shown: `{n}`.
    pub more_files: &'static str,
    /// Caption of the context: `{percent}`.
    pub context: &'static str,
    /// Used of the window: `{used}`, `{window}`.
    pub context_of: &'static str,
    /// Last reported token count when the model's window is unknown.
    pub context_tokens: &'static str,
    /// No usage reported yet.
    pub context_unknown: &'static str,
    /// The split is an estimate.
    pub context_estimate: &'static str,
    /// Names of the context's categories, in `context::CATEGORIES` order.
    pub categories: [&'static str; 5],
    /// Thousands of tokens: `{n}`.
    pub thousands: &'static str,
    /// Caption: the outbox.
    pub outbox: &'static str,
    /// Entries waiting: `{n}`.
    pub outbox_waiting: &'static str,
    /// Nothing waits.
    pub outbox_empty: &'static str,
    /// More entries wait than shown: `{n}`.
    pub outbox_more: &'static str,
    /// Caption: the MCP servers.
    pub mcp: &'static str,
    /// Servers that work: `{ok}`, `{n}`.
    pub mcp_count: &'static str,
    /// The list was not read yet.
    pub mcp_unknown: &'static str,
    /// A failed server: `{name}`, `{error}`.
    pub mcp_failed: &'static str,
    /// A failed server without a message: `{name}`.
    pub mcp_failed_bare: &'static str,
    /// A server waiting to restart: `{name}`.
    pub mcp_backoff: &'static str,
    /// More servers down than named: `{n}`.
    pub mcp_more_down: &'static str,
    /// Caption: the limits.
    pub limits: &'static str,
    /// A window's figure: `{percent}`, `{left}`.
    pub limit_line: &'static str,
    /// A window without a share: `{left}`.
    pub limit_unknown: &'static str,
    /// The window has reset since the value.
    pub limit_reset: &'static str,
    /// No limits reported yet.
    pub limits_empty: &'static str,
    /// Rail tooltip: the changes, `{added}`, `{removed}`, `{files}`.
    pub tip_changes: &'static str,
    /// Rail tooltip: no changes or unknown.
    pub tip_changes_none: &'static str,
    /// Rail tooltip: the context, `{percent}`, `{used}`, `{window}`.
    pub tip_context: &'static str,
    /// Rail tooltip: the context unknown.
    pub tip_context_none: &'static str,
    /// Rail tooltip: the outbox, `{n}`.
    pub tip_outbox: &'static str,
    /// Rail tooltip: all MCP servers work, `{n}`.
    pub tip_mcp_ok: &'static str,
    /// Rail tooltip: some MCP servers down, `{ok}`, `{n}`, `{names}`.
    pub tip_mcp_down: &'static str,
    /// Rail tooltip: the limit, `{name}`, `{percent}`, `{left}`.
    pub tip_limits: &'static str,
    /// Rail tooltip: no limits yet.
    pub tip_limits_none: &'static str,
    /// The rail's figure for servers down: `{n}`.
    pub rail_down: &'static str,
}

/// English.
pub const CARDS_EN: CardStrings = CardStrings {
    label: "Session overview",
    open_folder: "Open the folder",
    no_project: "No session open",
    changes: "Changes",
    no_changes: "No changes",
    reading: "Reading…",
    changes_failed: "No git changes here",
    more_files: "{n} more files",
    context: "Context · {percent} %",
    context_of: "{used} of {window}",
    context_tokens: "Context · {n} tokens",
    context_unknown: "Context · not reported yet",
    context_estimate: "Split estimated from the feed",
    categories: [
        "Instructions and tools",
        "Project files",
        "Command output",
        "MCP answers",
        "Conversation",
    ],
    thousands: "{n}k",
    outbox: "Outbox",
    outbox_waiting: "{n} to approve",
    outbox_empty: "Nothing waits",
    outbox_more: "{n} more",
    mcp: "MCP servers",
    mcp_count: "{ok} of {n}",
    mcp_unknown: "—",
    mcp_failed: "{name}: {error}",
    mcp_failed_bare: "{name}: failed",
    mcp_backoff: "{name}: restarting",
    mcp_more_down: "{n} more down",
    limits: "Provider limits",
    limit_line: "{percent} % · resets in {left}",
    limit_unknown: "resets in {left}",
    limit_reset: "reset since",
    limits_empty: "No data",
    tip_changes: "Changes: +{added} −{removed} in {files} files",
    tip_changes_none: "Changes: none",
    tip_context: "Context: {percent} % used, {used} of {window}",
    tip_context_none: "Context: not reported yet",
    tip_outbox: "Outbox: {n} to approve",
    tip_mcp_ok: "MCP servers: all {n} work",
    tip_mcp_down: "MCP servers: {ok} of {n} work. Down: {names}",
    tip_limits: "Limits: {name} {percent} %, resets in {left}",
    tip_limits_none: "No provider limit data",
    rail_down: "{n} down",
};

/// Russian.
pub const CARDS_RU: CardStrings = CardStrings {
    label: "Обзор сессии",
    open_folder: "Открыть папку",
    no_project: "Сессия не открыта",
    changes: "Изменения",
    no_changes: "Изменений нет",
    reading: "Читаю…",
    changes_failed: "Здесь нет изменений git",
    more_files: "Ещё файлов: {n}",
    context: "Контекст · {percent} %",
    context_of: "{used} из {window}",
    context_tokens: "Токенов в контексте · {n}",
    context_unknown: "Контекст · агент ещё не сообщил",
    context_estimate: "Разбивка — оценка по ленте",
    categories: [
        "Инструкции и инструменты",
        "Файлы проекта",
        "Вывод команд",
        "Ответы MCP",
        "Разговор",
    ],
    thousands: "{n} тыс.",
    outbox: "Исходящие",
    outbox_waiting: "{n} ждут подтверждения",
    outbox_empty: "Ничего не ждёт",
    outbox_more: "Ещё {n}",
    mcp: "Серверы MCP",
    mcp_count: "{ok} из {n}",
    mcp_unknown: "—",
    mcp_failed: "{name}: {error}",
    mcp_failed_bare: "{name}: упал",
    mcp_backoff: "{name}: перезапускается",
    mcp_more_down: "Ещё не работают: {n}",
    limits: "Лимиты провайдера",
    limit_line: "{percent} % · сброс через {left}",
    limit_unknown: "сброс через {left}",
    limit_reset: "уже сброшен",
    limits_empty: "Нет данных",
    tip_changes: "Изменения: +{added} −{removed}, файлов: {files}",
    tip_changes_none: "Изменений нет",
    tip_context: "Контекст: занято {percent} %, {used} из {window}",
    tip_context_none: "Контекст: агент ещё не сообщил",
    tip_outbox: "Исходящие: {n} ждут подтверждения",
    tip_mcp_ok: "Серверы MCP: все {n} работают",
    tip_mcp_down: "Серверы MCP: работают {ok} из {n}. Не работают: {names}",
    tip_limits: "Лимиты: {name} — {percent} %, сброс через {left}",
    tip_limits_none: "Нет данных о лимитах провайдера",
    rail_down: "сбой {n}",
};
