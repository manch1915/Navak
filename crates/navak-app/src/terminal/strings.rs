//! Strings of the terminal panel, in both languages. They reach the view
//! through [`crate::i18n::Strings::terminal`].

/// Strings of the terminal panel.
#[derive(Debug)]
pub struct TerminalStrings {
    /// The panel's name for screen readers and its header.
    pub label: &'static str,
    /// Tooltip of the close button.
    pub close_panel: &'static str,
    /// Tooltip of the new-terminal button.
    pub new_terminal: &'static str,
    /// Tooltip of the button that kills the terminal in front.
    pub close_terminal: &'static str,
    /// No session is open.
    pub no_session: &'static str,
    /// The list is read or a terminal opens.
    pub loading: &'static str,
    /// The session has no terminal yet.
    pub empty: &'static str,
    /// The button that opens one.
    pub open: &'static str,
    /// The screen is read.
    pub reading: &'static str,
    /// The shell exited: `{code}`.
    pub exited: &'static str,
    /// The button that opens the terminal again.
    pub reopen: &'static str,
    /// The engine runs as many terminals as it allows.
    pub limit: &'static str,
    /// The list or a terminal did not come: `{reason}`.
    pub failed: &'static str,
    /// The terminal is gone from the engine.
    pub gone: &'static str,
    /// A paste larger than the window sends.
    pub paste_too_large: &'static str,
    /// Typing went faster than the engine took it.
    pub input_dropped: &'static str,
    /// The confirmation of a paste of several lines: `{n}` lines.
    pub paste_confirm: &'static str,
    /// Its yes.
    pub paste_yes: &'static str,
    /// Its no.
    pub paste_no: &'static str,
    /// The confirmation before an address opens: `{url}`.
    pub link_confirm: &'static str,
    /// Its yes.
    pub link_yes: &'static str,
    /// Its no.
    pub link_no: &'static str,
    /// Scrolled back: `{n}` lines below.
    pub scrolled: &'static str,
    /// Keyboard selection is on.
    pub marking: &'static str,
    /// Copied.
    pub copied: &'static str,
    /// The keys, at the bottom.
    pub keys: &'static str,
    /// Tab titles of the shells: cmd, Windows PowerShell, PowerShell 7,
    /// another.
    pub shells: [&'static str; 4],
}

/// English.
pub const TERMINAL_EN: TerminalStrings = TerminalStrings {
    label: "Terminal",
    close_panel: "Hide the panel (Ctrl+`): the terminal keeps running",
    new_terminal: "New terminal (Ctrl+Shift+T)",
    close_terminal: "Close the terminal (Ctrl+Shift+W): its programs end",
    no_session: "Open a session to work in its folder",
    loading: "Starting…",
    empty: "No terminal in this session's folder yet",
    open: "Open a terminal",
    reading: "Reading the screen…",
    exited: "The shell exited with code {code}",
    reopen: "Open again",
    limit: "As many terminals run as the engine allows: close one first",
    failed: "No terminal: {reason}",
    gone: "The terminal is gone",
    paste_too_large: "The text is larger than 1 MB: not pasted",
    input_dropped: "Typing went faster than the terminal took it: part of it was not sent",
    paste_confirm: "Paste {n} lines? The shell runs each line as a command",
    paste_yes: "Paste",
    paste_no: "Cancel",
    link_confirm: "Open {url} in the browser?",
    link_yes: "Open",
    link_no: "Cancel",
    scrolled: "{n} lines below · Shift+End to the bottom",
    marking: "Selecting: arrows move · Enter copies · Esc ends",
    copied: "Copied",
    keys: "Ctrl+Shift+C copy · Ctrl+V paste · Ctrl+Shift+M select · Shift+PageUp history · F6 out",
    shells: ["cmd", "Windows PowerShell", "PowerShell", "shell"],
};

/// Russian.
pub const TERMINAL_RU: TerminalStrings = TerminalStrings {
    label: "Терминал",
    close_panel: "Скрыть панель (Ctrl+`): терминал продолжит работать",
    new_terminal: "Новый терминал (Ctrl+Shift+T)",
    close_terminal: "Закрыть терминал (Ctrl+Shift+W): его программы завершатся",
    no_session: "Откройте сессию, чтобы работать в её папке",
    loading: "Запускаю…",
    empty: "В папке этой сессии терминала ещё нет",
    open: "Открыть терминал",
    reading: "Читаю экран…",
    exited: "Оболочка завершилась с кодом {code}",
    reopen: "Открыть заново",
    limit: "Терминалов столько, сколько разрешает движок: сначала закройте один",
    failed: "Терминала нет: {reason}",
    gone: "Терминала больше нет",
    paste_too_large: "Текст больше 1 МБ: не вставлен",
    input_dropped: "Набор шёл быстрее, чем терминал принимал: часть не отправлена",
    paste_confirm: "Вставить {n} строк? Оболочка выполнит каждую строку как команду",
    paste_yes: "Вставить",
    paste_no: "Отмена",
    link_confirm: "Открыть {url} в браузере?",
    link_yes: "Открыть",
    link_no: "Отмена",
    scrolled: "Ниже ещё строк: {n} · Shift+End — вниз",
    marking: "Выделение: стрелки двигают · Enter копирует · Esc — выход",
    copied: "Скопировано",
    keys: "Ctrl+Shift+C копировать · Ctrl+V вставить · Ctrl+Shift+M выделить · Shift+PageUp история · F6 выйти",
    shells: ["cmd", "Windows PowerShell", "PowerShell", "оболочка"],
};
