//! Strings of ending one process of a session's tree, in both languages.
//! They reach the view through [`crate::side_panel::strings::PanelStrings`].

/// Strings of ending one process.
#[derive(Debug)]
pub struct ProcessStrings {
    /// The button: end the process.
    pub end: &'static str,
    /// Heading of the process's block.
    pub heading: &'static str,
    /// Only a session's processes are ended here.
    pub not_session: &'static str,
    /// Confirmation title: end `{name}` (`{pid}`)?
    pub confirm_title: &'static str,
    /// What ending it does.
    pub confirm_body: &'static str,
    /// The confirm button.
    pub confirm: &'static str,
    /// Under way.
    pub running: &'static str,
    /// Done: process `{pid}` ended.
    pub done: &'static str,
    /// It had ended already.
    pub gone: &'static str,
    /// Another process has the same id now.
    pub reused: &'static str,
    /// The engine does not end itself.
    pub engine_itself: &'static str,
    /// The engine is older than this.
    pub unsupported: &'static str,
    /// Failed: `{reason}`.
    pub failed: &'static str,
}

/// English.
pub const PROCESS_EN: ProcessStrings = ProcessStrings {
    end: "End process",
    heading: "Process",
    not_session: "Only a session's processes can be ended here.",
    confirm_title: "End {name} ({pid})?",
    confirm_body: "The process ends at once, without a normal exit. The session and its other processes keep running.",
    confirm: "End process",
    running: "Ending the process…",
    done: "Process {pid} ended",
    gone: "The process has already ended",
    reused: "This is another process with the same id",
    engine_itself: "The engine does not end itself",
    unsupported: "The engine is too old to end one process: update Navak",
    failed: "The process was not ended: {reason}",
};

/// Russian.
pub const PROCESS_RU: ProcessStrings = ProcessStrings {
    end: "Завершить процесс",
    heading: "Процесс",
    not_session: "Здесь завершаются только процессы сессий.",
    confirm_title: "Завершить {name} ({pid})?",
    confirm_body: "Процесс завершится сразу, без штатного выхода. Сессия и её другие процессы продолжат работу.",
    confirm: "Завершить",
    running: "Завершаю процесс…",
    done: "Процесс {pid} завершён",
    gone: "Процесс уже завершён",
    reused: "Это уже другой процесс с тем же номером",
    engine_itself: "Движок не завершает сам себя",
    unsupported: "Движок слишком старый, чтобы завершить один процесс: обновите Navak",
    failed: "Процесс не завершён: {reason}",
};
