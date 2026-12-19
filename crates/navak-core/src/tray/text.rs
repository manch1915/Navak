//! Tooltip and menu text of the notification-area icon in English and Russian.
//!
//! One `const` table per language of the same struct, as in the window: a
//! string missing in one language is a compile error, not a silent fallback.

/// Every string the icon shows, in one language.
#[derive(Debug, Clone, Copy)]
pub struct TrayStrings {
    /// Product name, the first word of every tooltip.
    pub app_name: &'static str,
    /// Tooltip: the engine is starting.
    pub starting: &'static str,
    /// Tooltip: nothing runs.
    pub idle: &'static str,
    /// Tooltip: this many sessions are working.
    pub working: fn(u32) -> String,
    /// Tooltip: this many sessions wait for the user.
    pub waiting: fn(u32) -> String,
    /// Tooltip: this many sessions failed.
    pub failed: fn(u32) -> String,
    /// Tooltip: the engine itself failed.
    pub engine_error: &'static str,
    /// Menu: show the window.
    pub open: &'static str,
    /// Menu: a waiting session without a title.
    pub untitled: &'static str,
    /// Menu: more waiting sessions than the menu lists.
    pub more_waiting: fn(u32) -> String,
    /// Menu: new session.
    pub new_session: &'static str,
    /// Menu: start at sign-in.
    pub autostart: &'static str,
    /// Menu: show the icon.
    pub show_icon: &'static str,
    /// Menu: quit.
    pub quit: &'static str,
}

/// English.
pub const EN: TrayStrings = TrayStrings {
    app_name: "Navak",
    starting: "starting",
    idle: "idle",
    working: |n| match n {
        1 => "1 session working".to_owned(),
        n => format!("{n} sessions working"),
    },
    waiting: |n| match n {
        1 => "1 session waits for you".to_owned(),
        n => format!("{n} sessions wait for you"),
    },
    failed: |n| match n {
        1 => "1 session failed".to_owned(),
        n => format!("{n} sessions failed"),
    },
    engine_error: "the engine reported an error",
    open: "Open Navak",
    untitled: "Untitled session",
    more_waiting: |n| format!("{n} more waiting…"),
    new_session: "New session",
    autostart: "Start at sign-in",
    show_icon: "Show icon",
    quit: "Quit",
};

/// Russian.
pub const RU: TrayStrings = TrayStrings {
    app_name: "Navak",
    starting: "запускается",
    idle: "простой",
    working: |n| format!("работает сессий: {n}"),
    waiting: |n| format!("ждут тебя: {n}"),
    failed: |n| format!("ошибка в сессиях: {n}"),
    engine_error: "ошибка движка",
    open: "Открыть Navak",
    untitled: "Сессия без названия",
    more_waiting: |n| format!("и ещё ждут: {n}…"),
    new_session: "Новая сессия",
    autostart: "Запускать при входе",
    show_icon: "Показывать значок",
    quit: "Выход",
};
