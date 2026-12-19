//! Strings of the right-hand panel (MCP and resources), in both languages.
//! They reach the views through [`crate::i18n::Strings::panels`].

/// Strings of the right-hand panel.
#[derive(Debug)]
pub struct PanelStrings {
    /// The panel's name for screen readers.
    pub label: &'static str,
    /// Tab: MCP servers.
    pub tab_mcp: &'static str,
    /// Tab: resources.
    pub tab_resources: &'static str,
    /// Tab: embedded browser.
    pub tab_browser: &'static str,
    /// Read-only preview configuration labels.
    pub(crate) preview: super::preview::PreviewStrings,
    /// Tooltip of the close button.
    pub close: &'static str,
    /// Something is being read.
    pub loading: &'static str,
    /// The engine is busy with it (`conflict`).
    pub reason_busy: &'static str,
    /// The engine does not know it any more.
    pub reason_not_found: &'static str,
    /// The engine refused (an older engine, a bad request).
    pub reason_rejected: &'static str,
    /// No connection.
    pub reason_unavailable: &'static str,
    /// The answer did not come.
    pub reason_unknown: &'static str,
    /// Anything else.
    pub reason_failed: &'static str,
    /// Bytes: kilo, mega, giga.
    pub units: [&'static str; 3],

    /// Keys of the MCP tab.
    pub mcp_keys: &'static str,
    /// `{ok}` of `{n}` servers work.
    pub mcp_summary: &'static str,
    /// The status bar: `MCP {ok}/{n}`.
    pub mcp_status_bar: &'static str,
    /// No servers configured.
    pub mcp_empty: &'static str,
    /// `mcp.toml` not taken: `{error}`.
    pub mcp_config_error: &'static str,
    /// The list was not read: `{reason}`.
    pub mcp_list_failed: &'static str,
    /// State words: stopped, starting, running, back-off, failed.
    pub states: [&'static str; 5],
    /// State marks, told apart without colour, same order.
    pub state_marks: [&'static str; 5],
    /// Back-off: tried again in `{n}` s.
    pub backoff_in: &'static str,
    /// Policies: parallel, serial, exclusive.
    pub policies: [&'static str; 3],
    /// `{n}` tools.
    pub tools: &'static str,
    /// `{n}` in flight.
    pub in_flight: &'static str,
    /// `{n}` waiting.
    pub queued: &'static str,
    /// Held by `{client}`.
    pub held_by: &'static str,
    /// `{n}` restarts.
    pub restarts: &'static str,
    /// `{calls}` calls, `{errors}` failed.
    pub calls: &'static str,
    /// Actions: restart, stop, release.
    pub actions: [&'static str; 3],
    /// Under way, same order; `{s}` seconds so far.
    pub running: [&'static str; 3],
    /// Done, same order.
    pub done: [&'static str; 3],
    /// Release found nobody holding it.
    pub not_held: &'static str,
    /// `{action}` failed: `{reason}`.
    pub action_failed: &'static str,
    /// The last failure of the server.
    pub last_error: &'static str,
    /// Heading of the journal of `{server}`.
    pub journal: &'static str,
    /// No calls yet.
    pub journal_empty: &'static str,
    /// The journal was not read.
    pub journal_failed: &'static str,
    /// Call outcomes: ok, tool error, timeout, cancelled, rejected, server failure.
    pub outcomes: [&'static str; 6],
    /// Heading of the waiting calls.
    pub queue_heading: &'static str,
    /// `{client}` waits `{s}` s.
    pub queue_entry: &'static str,
    /// Heading of the profiles.
    pub profiles: &'static str,
    /// The default profile's mark.
    pub profile_default: &'static str,
    /// The open session's profile: `{profile}`.
    pub session_profile: &'static str,
    /// A changed profile takes effect when the session wakes.
    pub profile_on_wake: &'static str,
    /// A profile's servers when it has none.
    pub profile_no_servers: &'static str,
    /// Heading of Codex's servers.
    pub codex_heading: &'static str,
    /// How Codex gets the profile's servers.
    pub codex_gateway: &'static str,
    /// A Codex session with servers of its own: `{title}`, `{n}`.
    pub codex_unmanaged: &'static str,
    /// No live Codex session reported servers of its own.
    pub codex_none: &'static str,

    /// Keys of the resources tab.
    pub res_keys: &'static str,
    /// The engine.
    pub res_engine: &'static str,
    /// An MCP server: `MCP {name}`.
    pub res_mcp: &'static str,
    /// Column headings: what, memory, processor, processes.
    pub res_columns: [&'static str; 4],
    /// The order: memory, processor, processes.
    pub res_sort: [&'static str; 3],
    /// `Order: {key}`.
    pub res_sort_label: &'static str,
    /// Total: `{memory}`, `{n}` processes.
    pub res_total: &'static str,
    /// The snapshot took `{ms}` ms of `{n}` system processes.
    pub res_cost: &'static str,
    /// The engine against its budget: `{memory}` of `{budget}`.
    pub res_engine_budget: &'static str,
    /// Over its budget.
    pub res_over_budget: &'static str,
    /// The snapshot is `{s}` s old.
    pub res_stale: &'static str,
    /// No fresh snapshot: `{reason}`.
    pub res_stale_error: &'static str,
    /// No living session.
    pub res_empty: &'static str,
    /// Actions: sleep, kill.
    pub res_actions: [&'static str; 2],
    /// Under way, same order.
    pub res_running: [&'static str; 2],
    /// Asleep now.
    pub res_slept: &'static str,
    /// Kill outcomes: killed, had no process, start cancelled.
    pub res_killed: [&'static str; 3],
    /// The agent waits for an answer: sleeping or killing closes the question.
    pub res_waiting: &'static str,
    /// Confirmation title: kill `{title}`?
    pub kill_title: &'static str,
    /// What killing does.
    pub kill_body: &'static str,
    /// A turn is running.
    pub kill_turn: &'static str,
    /// The agent waits for an answer.
    pub kill_request: &'static str,
    /// Cancel.
    pub kill_cancel: &'static str,
    /// Kill.
    pub kill_confirm: &'static str,
    /// Keys of the confirmation.
    pub kill_keys: &'static str,
    /// Confirmation title for a server with calls under way: `{action}`
    /// `{server}`?
    pub mcp_confirm_title: &'static str,
    /// What stopping or restarting it does to `{n}` calls under way.
    pub mcp_confirm_body: &'static str,
    /// The overview cards and the rail.
    pub cards: super::cards::strings::CardStrings,
    /// Changing MCP servers and profiles.
    pub edit: crate::mcp_panel::strings::EditStrings,
    /// Ending one process of a session's tree.
    pub process: crate::resources::strings::ProcessStrings,
}

/// English.
pub const PANELS_EN: PanelStrings = PanelStrings {
    label: "Side panel",
    tab_mcp: "MCP",
    tab_resources: "Resources",
    tab_browser: "Browser",
    preview: super::preview::EN,
    close: "Close panel · Esc",
    loading: "Reading…",
    reason_busy: "the session is busy",
    reason_not_found: "the engine no longer knows it",
    reason_rejected: "the engine refused",
    reason_unavailable: "no connection to the engine",
    reason_unknown: "no answer came; the state is read again",
    reason_failed: "something went wrong, details are in the log",
    units: ["KB", "MB", "GB"],
    mcp_keys: "↑↓ server · Enter journal · R restart · S stop · L release · Esc close",
    mcp_summary: "{ok} of {n} servers work",
    mcp_status_bar: "MCP {ok}/{n}",
    mcp_empty: "No MCP servers yet",
    mcp_config_error: "mcp.toml was not taken: {error}",
    mcp_list_failed: "The server list was not read: {reason}",
    states: [
        "waits for a call",
        "starting",
        "running",
        "paused after a failure",
        "failed",
    ],
    state_marks: ["○", "◐", "●", "◔", "✕"],
    backoff_in: "next try in {n} s",
    policies: ["parallel", "one call at a time", "one session at a time"],
    tools: "Tools: {n}",
    in_flight: "{n} running",
    queued: "{n} waiting",
    held_by: "held by {client}",
    restarts: "{n} restarts",
    calls: "{calls} calls, {errors} failed",
    actions: ["Restart", "Stop", "Release"],
    running: ["Restarting… {s} s", "Stopping…", "Releasing…"],
    done: ["Restarted", "Stopped", "Released"],
    not_held: "Nobody held it any more",
    action_failed: "{action} failed: {reason}",
    last_error: "Last failure",
    journal: "Recent calls of {server}",
    journal_empty: "No calls yet",
    journal_failed: "The journal was not read",
    outcomes: [
        "ok",
        "tool error",
        "timed out",
        "cancelled",
        "refused",
        "server failed",
    ],
    queue_heading: "Waiting",
    queue_entry: "{client} waits {s} s",
    profiles: "Profiles",
    profile_default: "default",
    session_profile: "Open session: {profile}",
    profile_on_wake: "takes effect when the session wakes",
    profile_no_servers: "no servers",
    codex_heading: "Codex",
    codex_gateway: "Codex sessions get their profile's servers through Navak's gateway, like Claude Code",
    codex_unmanaged: "{title}: {n} servers from Codex's own settings, not managed by Navak",
    codex_none: "No running Codex session has servers of its own",
    res_keys: "↑↓ row · →← open · Z sleep · Del kill · O order · Esc close",
    res_engine: "Engine",
    res_mcp: "MCP {name}",
    res_columns: ["What", "Memory", "CPU", "Proc."],
    res_sort: ["memory", "processor", "processes"],
    res_sort_label: "Order: {key}",
    res_total: "Total {memory} · {n} processes",
    res_cost: "Snapshot took {ms} ms, {n} processes in the system",
    res_engine_budget: "Engine {memory} of {budget}",
    res_over_budget: "over budget",
    res_stale: "The snapshot is {s} s old: figures may be out of date",
    res_stale_error: "No fresh snapshot: {reason}",
    res_empty: "No session is awake: sleeping sessions take no memory.",
    res_actions: ["Sleep", "Kill…"],
    res_running: ["Putting to sleep…", "Ending processes…"],
    res_slept: "Asleep",
    res_killed: [
        "Processes ended",
        "It had no processes",
        "Start cancelled, queue paused",
    ],
    res_waiting: "Waits for your answer: sleep or kill closes the question",
    kill_title: "Kill “{title}”?",
    kill_body: "Its processes end at once, without a normal exit. The conversation stays; the next message starts the session again.",
    kill_turn: "A turn is running: it stops, and what the agent had not saved is lost.",
    kill_request: "The agent waits for your answer: the question closes.",
    kill_cancel: "Cancel",
    kill_confirm: "Kill",
    kill_keys: "Tab switch · Enter choose · Esc cancel",
    mcp_confirm_title: "{action} {server}?",
    mcp_confirm_body: "Calls under way: {n}. They are interrupted, and the agents that made them get an error.",
    cards: super::cards::strings::CARDS_EN,
    edit: crate::mcp_panel::strings::EDIT_EN,
    process: crate::resources::strings::PROCESS_EN,
};

/// Russian.
pub const PANELS_RU: PanelStrings = PanelStrings {
    label: "Боковая панель",
    tab_mcp: "MCP",
    tab_resources: "Ресурсы",
    tab_browser: "Браузер",
    preview: super::preview::RU,
    close: "Закрыть панель · Esc",
    loading: "Читаю…",
    reason_busy: "сессия занята",
    reason_not_found: "движок её больше не знает",
    reason_rejected: "движок отказал",
    reason_unavailable: "нет связи с движком",
    reason_unknown: "ответ не пришёл, состояние перечитывается",
    reason_failed: "что-то пошло не так, подробности в журнале",
    units: ["КБ", "МБ", "ГБ"],
    mcp_keys: "↑↓ сервер · Enter журнал · R перезапустить · S остановить · L освободить · Esc закрыть",
    mcp_summary: "Работают {ok} из {n}",
    mcp_status_bar: "MCP {ok}/{n}",
    mcp_empty: "Пока нет серверов MCP",
    mcp_config_error: "mcp.toml не принят: {error}",
    mcp_list_failed: "Список серверов не прочитан: {reason}",
    states: [
        "ждёт вызова",
        "запускается",
        "работает",
        "пауза после сбоя",
        "сбой",
    ],
    state_marks: ["○", "◐", "●", "◔", "✕"],
    backoff_in: "повтор через {n} с",
    policies: ["параллельно", "по одному вызову", "одна сессия"],
    tools: "Инструменты: {n}",
    in_flight: "в работе {n}",
    queued: "в очереди {n}",
    held_by: "держит {client}",
    restarts: "перезапусков {n}",
    calls: "вызовов {calls}, ошибок {errors}",
    actions: ["Перезапустить", "Остановить", "Освободить"],
    running: ["Перезапускаю… {s} с", "Останавливаю…", "Освобождаю…"],
    done: ["Перезапущен", "Остановлен", "Освобождён"],
    not_held: "Его уже никто не держал",
    action_failed: "{action}: не удалось — {reason}",
    last_error: "Последний сбой",
    journal: "Последние вызовы {server}",
    journal_empty: "Вызовов ещё не было",
    journal_failed: "Журнал не прочитан",
    outcomes: [
        "ок",
        "ошибка инструмента",
        "время вышло",
        "отменён",
        "отказ",
        "сбой сервера",
    ],
    queue_heading: "Ждут",
    queue_entry: "{client} ждёт {s} с",
    profiles: "Профили",
    profile_default: "по умолчанию",
    session_profile: "Открытая сессия: {profile}",
    profile_on_wake: "применится при пробуждении",
    profile_no_servers: "без серверов",
    codex_heading: "Codex",
    codex_gateway: "Сессии Codex получают серверы своего профиля через шлюз Navak, как Claude Code",
    codex_unmanaged: "{title}: серверов из собственных настроек Codex — {n}, Navak ими не управляет",
    codex_none: "Ни у одной работающей сессии Codex нет своих серверов",
    res_keys: "↑↓ строка · →← раскрыть · Z усыпить · Del убить · O порядок · Esc закрыть",
    res_engine: "Движок",
    res_mcp: "MCP {name}",
    res_columns: ["Что", "Память", "ЦП", "Проц."],
    res_sort: ["память", "процессор", "процессы"],
    res_sort_label: "Порядок: {key}",
    res_total: "Всего {memory} · процессов {n}",
    res_cost: "Снимок занял {ms} мс, процессов в системе {n}",
    res_engine_budget: "Движок {memory} из {budget}",
    res_over_budget: "сверх бюджета",
    res_stale: "Снимку {s} с: цифры могли устареть",
    res_stale_error: "Свежего снимка нет: {reason}",
    res_empty: "Живых сессий нет: спящие память не занимают.",
    res_actions: ["Усыпить", "Убить…"],
    res_running: ["Усыпляю…", "Завершаю процессы…"],
    res_slept: "Усыплена",
    res_killed: [
        "Процессы завершены",
        "Процессов уже не было",
        "Запуск отменён, очередь на паузе",
    ],
    res_waiting: "Ждёт вашего ответа: усыпление или убийство закроет вопрос",
    kill_title: "Убить «{title}»?",
    kill_body: "Процессы сессии завершатся сразу, без штатного выхода. Беседа сохранится, следующее сообщение поднимет сессию заново.",
    kill_turn: "Идёт ход: он прервётся, несохранённое агентом пропадёт.",
    kill_request: "Агент ждёт вашего ответа: вопрос закроется.",
    kill_cancel: "Отмена",
    kill_confirm: "Убить",
    kill_keys: "Tab — другая кнопка · Enter — выбрать · Esc — отмена",
    mcp_confirm_title: "{action} {server}?",
    mcp_confirm_body: "Вызовов в работе: {n}. Они прервутся, агенты, которые их сделали, получат ошибку.",
    cards: super::cards::strings::CARDS_RU,
    edit: crate::mcp_panel::strings::EDIT_RU,
    process: crate::resources::strings::PROCESS_RU,
};
