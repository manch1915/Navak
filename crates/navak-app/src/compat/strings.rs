//! Strings of the compatibility check, in both languages. They reach the
//! view through [`crate::i18n::Strings::compat`].

/// Strings of the compatibility check.
#[derive(Debug)]
pub struct CompatStrings {
    /// The settings section's name.
    pub title: &'static str,
    /// The line under its heading.
    pub hint: &'static str,
    /// Row: the CLI version.
    pub version: &'static str,
    /// The version could not be read.
    pub version_unknown: &'static str,
    /// Row: the last check.
    pub last: &'static str,
    /// No check ran yet.
    pub never: &'static str,
    /// Passed: `{version}`, `{when}`, `{s}` seconds.
    pub passed: &'static str,
    /// Failed: `{version}`, `{when}`, exit code `{code}`.
    pub failed: &'static str,
    /// Did not finish: `{version}`, `{when}`.
    pub no_exit: &'static str,
    /// A check runs now.
    pub running: &'static str,
    /// Button: check now.
    pub check_now: &'static str,
    /// No check command is set.
    pub not_configured: &'static str,
    /// The engine is too old.
    pub unsupported: &'static str,
    /// The status is being read.
    pub loading: &'static str,
    /// Failed: `{reason}`.
    pub call_failed: &'static str,
    /// Heading of the output's tail.
    pub output: &'static str,
    /// Why the embedded viewer needs a runtime.
    pub runtime_missing: &'static str,
    /// The availability check could not finish.
    pub runtime_read_failed: &'static str,
    /// Link to Microsoft's WebView2 page.
    pub runtime_page: &'static str,
    /// The link's accessible name and tooltip.
    pub runtime_page_hint: &'static str,
    /// Retry a failed runtime check.
    pub runtime_retry: &'static str,
    /// The retry button's accessible name and tooltip.
    pub runtime_retry_hint: &'static str,
}

/// English.
pub const COMPAT_EN: CompatStrings = CompatStrings {
    title: "Compatibility",
    hint: "After an update of Claude Code the engine runs your check command and warns when it fails",
    version: "Claude Code version",
    version_unknown: "not read",
    last: "Last check",
    never: "No check ran yet",
    passed: "Passed on {version} · {when} · {s} s",
    failed: "Failed on {version} · {when} · exit code {code}",
    no_exit: "Did not finish on {version} · {when}",
    running: "Checking…",
    check_now: "Check now",
    not_configured: "No check command: set [schedule] compat_command and compat_dir in config.toml",
    unsupported: "The engine is too old for the compatibility check: update Navak",
    loading: "Reading…",
    call_failed: "Did not go: {reason}",
    output: "Last lines of the output",
    runtime_missing: "Install WebView2 to view pages.",
    runtime_read_failed: "Could not check the WebView2 version.",
    runtime_page: "Microsoft website",
    runtime_page_hint: "Open the WebView2 download page on Microsoft’s website",
    runtime_retry: "Retry",
    runtime_retry_hint: "Check for the WebView2 Runtime again",
};

/// Russian.
pub const COMPAT_RU: CompatStrings = CompatStrings {
    title: "Совместимость",
    hint: "После обновления Claude Code движок запускает вашу команду проверки и предупреждает о провале",
    version: "Версия Claude Code",
    version_unknown: "не прочитана",
    last: "Последняя проверка",
    never: "Проверок ещё не было",
    passed: "Прошла на {version} · {when} · {s} с",
    failed: "Провалилась на {version} · {when} · код выхода {code}",
    no_exit: "Не завершилась на {version} · {when}",
    running: "Проверяю…",
    check_now: "Проверить сейчас",
    not_configured: "Нет команды проверки: задайте [schedule] compat_command и compat_dir в config.toml",
    unsupported: "Движок слишком старый для проверки совместимости: обновите Navak",
    loading: "Читаю…",
    call_failed: "Не получилось: {reason}",
    output: "Последние строки вывода",
    runtime_missing: "Для просмотра страниц установите WebView2.",
    runtime_read_failed: "Не удалось проверить версию WebView2.",
    runtime_page: "Сайт Microsoft",
    runtime_page_hint: "Открыть страницу загрузки WebView2 на сайте Microsoft",
    runtime_retry: "Повторить",
    runtime_retry_hint: "Ещё раз проверить наличие WebView2 Runtime",
};
