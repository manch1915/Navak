//! Strings of changing MCP servers and profiles from the panel, in both
//! languages. They reach the view through
//! [`crate::side_panel::strings::PanelStrings::edit`].

/// Strings of the MCP editor.
#[derive(Debug)]
pub struct EditStrings {
    /// Opens the form for a new server.
    pub add_server: &'static str,
    /// Opens the form of a server or a profile.
    pub edit: &'static str,
    /// Asks to remove a server or a profile.
    pub remove: &'static str,
    /// Removing `{server}` also deletes its secrets.
    pub remove_server_confirm: &'static str,
    /// Removing profile `{profile}`.
    pub remove_profile_confirm: &'static str,
    /// The removal's own button.
    pub remove_confirm: &'static str,
    /// Cancel.
    pub cancel: &'static str,
    /// Heading of a new server's form.
    pub form_new_server: &'static str,
    /// Heading of `{server}`'s form.
    pub form_edit_server: &'static str,
    /// The transports: a program, HTTP.
    pub transports: [&'static str; 2],
    /// Field labels: name, command, arguments, folder, variables, URL, headers.
    pub fields: [&'static str; 7],
    /// Heading of the secrets.
    pub secrets: &'static str,
    /// Placeholder of a secret's name.
    pub secret_name: &'static str,
    /// Placeholder of a secret's value: short, the field is narrow.
    pub secret_value: &'static str,
    /// Under the secrets: an empty value keeps the stored one.
    pub secrets_keep: &'static str,
    /// What is wrong: name, command, URL, variables, headers, secret.
    pub problems: [&'static str; 6],
    /// Save.
    pub save: &'static str,
    /// Saving.
    pub saving: &'static str,
    /// Saving rewrites `mcp.toml`.
    pub rewrite_note: &'static str,
    /// The file was edited by hand: nothing written.
    pub changed: &'static str,
    /// Reads the file again.
    pub reload: &'static str,
    /// `{message}` of a conflict.
    pub conflict: &'static str,
    /// A field refused: `{message}`.
    pub bad_request: &'static str,
    /// Not found: `{message}`.
    pub not_found: &'static str,
    /// The engine is too old to change anything.
    pub unsupported: &'static str,
    /// Not done: `{reason}`.
    pub failed: &'static str,
    /// The question about the old program's rules.
    pub keep_rules: &'static str,
    /// The question about the old program's secrets.
    pub keep_secrets: &'static str,
    /// Keep them.
    pub keep: &'static str,
    /// Heading of the held servers.
    pub held_title: &'static str,
    /// What changed for `{server}`: `{old}` → `{new}`.
    pub held_change: &'static str,
    /// Stands for an old program nobody approved.
    pub held_none: &'static str,
    /// What carries over: `{what}`.
    pub held_keeps: &'static str,
    /// Rules: `{ids}`.
    pub held_rules: &'static str,
    /// Secrets: `{names}`.
    pub held_secrets: &'static str,
    /// Approves the held servers.
    pub held_confirm: &'static str,
    /// Opens the form for a new profile.
    pub new_profile: &'static str,
    /// Heading of profile `{profile}`'s form.
    pub form_profile: &'static str,
    /// Placeholder of a profile's name.
    pub profile_name: &'static str,
    /// A profile name the engine would refuse.
    pub bad_profile: &'static str,
    /// Moves the open session to this profile.
    pub use_profile: &'static str,
    /// The session gets the new servers with its next turn.
    pub next_turn: &'static str,
    /// The taskbar badge read out: `{n}` sessions wait.
    pub badge: &'static str,
    /// Importing from Claude Code.
    pub import: &'static super::import::ImportStrings,
    /// Account connections offered by the gateway.
    pub(crate) connectors: &'static super::connectors::Words,
}

/// English.
pub const EDIT_EN: EditStrings = EditStrings {
    add_server: "Add server",
    edit: "Edit",
    remove: "Remove…",
    remove_server_confirm: "Remove {server}? Its secrets in Windows Credential Manager are deleted too.",
    remove_profile_confirm: "Remove profile {profile}?",
    remove_confirm: "Remove",
    cancel: "Cancel",
    form_new_server: "New server",
    form_edit_server: "Server {server}",
    transports: ["Program (stdio)", "HTTP"],
    fields: [
        "Name",
        "Command",
        "Arguments, separated by spaces",
        "Working folder (optional)",
        "Variables: KEY=value, …",
        "URL",
        "Headers: Name: value, …",
    ],
    secrets: "Secrets, kept in Windows Credential Manager",
    secret_name: "NAME",
    secret_value: "value",
    secrets_keep: "An empty value keeps the one stored.",
    problems: [
        "A name takes a-z, 0-9, _ and -",
        "Say which program to run",
        "Give the server's URL",
        "Write variables as KEY=value, separated by commas",
        "Write headers as Name: value, separated by commas",
        "A secret value needs a name",
    ],
    save: "Save",
    saving: "Saving…",
    rewrite_note: "Saving from here rewrites mcp.toml: its comments and key order are lost; the previous file stays in mcp.toml.bak.",
    changed: "mcp.toml was changed outside Navak, nothing was written. Read the file again, then repeat the change.",
    reload: "Read file again",
    conflict: "Not done: {message}",
    bad_request: "The engine refused a field: {message}",
    not_found: "Not found: {message}",
    unsupported: "This engine cannot change servers from the window; update it.",
    failed: "Not done: {reason}",
    keep_rules: "Tool rules allowed this server by name for its old program. Keep them for the new one?",
    keep_secrets: "Secrets stored for this server belonged to its old program. Keep them for the new one?",
    keep: "Keep",
    held_title: "mcp.toml gives these servers a program you have not approved. They keep the old one until you confirm.",
    held_change: "{server}: {old} → {new}",
    held_none: "nothing approved",
    held_keeps: "Carries over: {what}",
    held_rules: "rules {ids}",
    held_secrets: "secrets {names}",
    held_confirm: "Confirm",
    new_profile: "New profile",
    form_profile: "Profile {profile}",
    profile_name: "name: a-z, 0-9, _ and -",
    bad_profile: "A profile name takes a-z, 0-9, _ and -, and cannot be “all”",
    use_profile: "Use in this session",
    next_turn: "new servers from the next turn",
    badge: "Sessions waiting for you: {n}",
    import: &super::import::IMPORT_EN,
    connectors: &super::connectors::EN,
};

/// Russian.
pub const EDIT_RU: EditStrings = EditStrings {
    add_server: "Добавить сервер",
    edit: "Изменить",
    remove: "Удалить…",
    remove_server_confirm: "Удалить {server}? Его секреты в диспетчере учётных данных Windows тоже удалятся.",
    remove_profile_confirm: "Удалить профиль {profile}?",
    remove_confirm: "Удалить",
    cancel: "Отмена",
    form_new_server: "Новый сервер",
    form_edit_server: "Сервер {server}",
    transports: ["Программа (stdio)", "HTTP"],
    fields: [
        "Имя",
        "Команда",
        "Аргументы через пробел",
        "Рабочая папка (необязательно)",
        "Переменные: КЛЮЧ=значение, …",
        "Адрес (URL)",
        "Заголовки: Имя: значение, …",
    ],
    secrets: "Секреты, хранятся в диспетчере учётных данных Windows",
    secret_name: "ИМЯ",
    secret_value: "значение",
    secrets_keep: "Пустое значение оставляет сохранённое.",
    problems: [
        "В имени только a-z, 0-9, _ и -",
        "Укажите, какую программу запускать",
        "Укажите адрес сервера",
        "Переменные пишутся как КЛЮЧ=значение через запятую",
        "Заголовки пишутся как Имя: значение через запятую",
        "У значения секрета должно быть имя",
    ],
    save: "Сохранить",
    saving: "Сохраняю…",
    rewrite_note: "Сохранение отсюда переписывает mcp.toml: комментарии и порядок ключей пропадут, прежний файл останется в mcp.toml.bak.",
    changed: "mcp.toml изменён вне Navak, ничего не записано. Перечитайте файл и повторите изменение.",
    reload: "Перечитать файл",
    conflict: "Не сделано: {message}",
    bad_request: "Движок не принял поле: {message}",
    not_found: "Не найдено: {message}",
    unsupported: "Этот движок не умеет менять серверы из окна, обновите его.",
    failed: "Не сделано: {reason}",
    keep_rules: "Правила по инструментам разрешали этот сервер по имени для старой программы. Оставить их для новой?",
    keep_secrets: "Секреты этого сервера были у старой программы. Оставить их для новой?",
    keep: "Оставить",
    held_title: "mcp.toml даёт этим серверам программу, которую вы не одобряли. Пока не подтвердите, работает прежняя.",
    held_change: "{server}: {old} → {new}",
    held_none: "ничего не одобрено",
    held_keeps: "Перейдут к новой: {what}",
    held_rules: "правила {ids}",
    held_secrets: "секреты {names}",
    held_confirm: "Подтвердить",
    new_profile: "Новый профиль",
    form_profile: "Профиль {profile}",
    profile_name: "имя: a-z, 0-9, _ и -",
    bad_profile: "В имени профиля только a-z, 0-9, _ и -, и оно не может быть «all»",
    use_profile: "Включить в этой сессии",
    next_turn: "новые серверы — со следующего хода",
    badge: "Ждут вашего ответа: {n}",
    import: &super::import::IMPORT_RU,
    connectors: &super::connectors::RU,
};
