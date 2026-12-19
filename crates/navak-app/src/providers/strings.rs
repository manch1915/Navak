//! Strings of the providers section of the settings, in both languages.
//! They reach the views through [`crate::i18n::Strings::providers`].

/// Strings of the providers section.
#[derive(Debug)]
pub struct ProvidersStrings {
    /// The section's name in the list and its heading.
    pub title: &'static str,
    /// The line under the heading.
    pub hint: &'static str,
    /// The list is being read.
    pub loading: &'static str,
    /// The engine is older and has no providers.
    pub unsupported: &'static str,
    /// The list could not be read.
    pub load_failed: &'static str,
    /// Button: read again.
    pub retry: &'static str,
    /// Mark of the default provider.
    pub default_mark: &'static str,
    /// Runs through Claude Code.
    pub runtime_claude: &'static str,
    /// Runs through Codex.
    pub runtime_codex: &'static str,
    /// Built in: the agent's own sign-in.
    pub builtin: &'static str,
    /// Custom: its own key.
    pub custom: &'static str,
    /// No key stored for a custom provider.
    pub no_key: &'static str,
    /// Models count; `{count}`.
    pub models: &'static str,
    /// Connected.
    pub status_connected: &'static str,
    /// The CLI is not installed.
    pub status_not_installed: &'static str,
    /// Not signed in.
    pub status_signed_out: &'static str,
    /// Limit reached.
    pub status_limit: &'static str,
    /// Error.
    pub status_unavailable: &'static str,
    /// Not checked yet.
    pub status_unknown: &'static str,
    /// Problems, by `ProviderProblem`.
    pub problem_cli_not_found: &'static str,
    /// The configured CLI path is gone.
    pub problem_cli_path_missing: &'static str,
    /// Not signed in to the CLI.
    pub problem_not_signed_in: &'static str,
    /// No key stored.
    pub problem_key_missing: &'static str,
    /// The key belongs to another address.
    pub problem_key_address: &'static str,
    /// The address does not answer.
    pub problem_unreachable: &'static str,
    /// The key was refused.
    pub problem_bad_key: &'static str,
    /// The account has no funds.
    pub problem_funds: &'static str,
    /// The model is unknown to the provider.
    pub problem_model: &'static str,
    /// Too many requests.
    pub problem_rate: &'static str,
    /// The provider's server failed.
    pub problem_server: &'static str,
    /// A TLS failure.
    pub problem_tls: &'static str,
    /// The address is not an API.
    pub problem_not_api: &'static str,
    /// Anything else.
    pub problem_other: &'static str,
    /// Until when the limit lasts; `{time}`.
    pub resumes: &'static str,
    /// Button: check.
    pub check: &'static str,
    /// Checking.
    pub checking: &'static str,
    /// The check passed; `{ms}`.
    pub check_ok: &'static str,
    /// The check failed with an HTTP status; `{what}`, `{status}`.
    pub check_failed_status: &'static str,
    /// The check failed; `{what}`.
    pub check_failed: &'static str,
    /// Button: make default.
    pub make_default: &'static str,
    /// Button: edit.
    pub edit: &'static str,
    /// Button: delete.
    pub delete: &'static str,
    /// The deletion question; `{name}`.
    pub delete_question: &'static str,
    /// Counting what uses it.
    pub delete_counting: &'static str,
    /// What uses it; `{sessions}`, `{tasks}`.
    pub delete_uses: &'static str,
    /// Nothing uses it.
    pub delete_unused: &'static str,
    /// Button: delete for good.
    pub delete_confirm: &'static str,
    /// Button: keep.
    pub keep: &'static str,
    /// Button: add a custom provider.
    pub add: &'static str,
    /// The row of the add button.
    pub add_title: &'static str,
    /// Hint of the add button.
    pub add_hint: &'static str,
    /// The form's heading for a new provider.
    pub form_new: &'static str,
    /// The form's heading for a stored one; `{name}`.
    pub form_edit: &'static str,
    /// Field: name.
    pub field_name: &'static str,
    /// Placeholder of the name.
    pub field_name_placeholder: &'static str,
    /// Field: API address.
    pub field_url: &'static str,
    /// Hint of the address.
    pub field_url_hint: &'static str,
    /// Field: key.
    pub field_key: &'static str,
    /// Hint of the key.
    pub field_key_hint: &'static str,
    /// Placeholder of the key for a new provider.
    pub field_key_placeholder: &'static str,
    /// Placeholder of the key when one is stored.
    pub field_key_stored: &'static str,
    /// Field: models.
    pub field_models: &'static str,
    /// Hint of the models.
    pub field_models_hint: &'static str,
    /// Placeholder of the models.
    pub field_models_placeholder: &'static str,
    /// The agent of a custom provider.
    pub agent: &'static str,
    /// The warning under the form.
    pub warning: &'static str,
    /// Button: save.
    pub save: &'static str,
    /// Saving.
    pub saving: &'static str,
    /// Button: check the draft.
    pub check_draft: &'static str,
    /// Button: cancel.
    pub cancel: &'static str,
    /// The keys of the form.
    pub form_keys: &'static str,
    /// Field problems.
    pub need_name: &'static str,
    /// The name is too long.
    pub name_too_long: &'static str,
    /// The address is empty.
    pub need_url: &'static str,
    /// Not http(s).
    pub url_scheme: &'static str,
    /// Plain http to another computer.
    pub url_insecure: &'static str,
    /// The address holds a key.
    pub url_secret: &'static str,
    /// A key is needed.
    pub need_key: &'static str,
    /// A model is needed.
    pub need_models: &'static str,
    /// Too many models.
    pub too_many_models: &'static str,
    /// Refusals.
    pub refused_changed: &'static str,
    /// Deleted elsewhere.
    pub refused_gone: &'static str,
    /// The engine refused; `{reason}`.
    pub refused: &'static str,
    /// The engine refused without words.
    pub refused_plain: &'static str,
    /// The engine is not reachable.
    pub failed_unavailable: &'static str,
    /// Any other failure.
    pub failed: &'static str,
    /// Button: the agent CLI's own sign-in.
    pub sign_in: &'static str,
    /// The console opened; {name}, {command}.
    pub sign_in_opened: &'static str,
    /// The console did not open; {name}, {command}.
    pub sign_in_failed: &'static str,
    /// A test run opens no console; {command}.
    pub sign_in_skipped: &'static str,
    /// Heading of the added agents.
    pub acp_title: &'static str,
    /// The line under that heading.
    pub acp_hint: &'static str,
    /// What an added agent is.
    pub acp_kind: &'static str,
    /// Mark of an agent that runs commands past the outbox.
    pub acp_unguarded: &'static str,
    /// What the mark means.
    pub acp_unguarded_hint: &'static str,
    /// Its program is there.
    pub acp_ready: &'static str,
    /// Its program was not found.
    pub acp_not_found: &'static str,
    /// Kept without the owner's word: it never starts.
    pub acp_not_allowed: &'static str,
    /// The engine did not say.
    pub acp_unknown: &'static str,
    /// Button: remove an added agent.
    pub remove: &'static str,
    /// The removal question; {name}.
    pub remove_question: &'static str,
    /// What the removal does.
    pub remove_detail: &'static str,
}

/// English.
pub const PROVIDERS_EN: ProvidersStrings = ProvidersStrings {
    title: "Providers",
    hint: "Where sessions get their models; new sessions get the default",
    loading: "Reading the providers…",
    unsupported: "This engine has no providers. Update Navak to use them.",
    load_failed: "Could not read the providers.",
    retry: "Try again",
    default_mark: "Default",
    runtime_claude: "Claude Code",
    runtime_codex: "Codex",
    builtin: "own sign-in",
    custom: "own key",
    no_key: "no key",
    models: "{count} models",
    status_connected: "Connected",
    status_not_installed: "Not installed",
    status_signed_out: "Not signed in",
    status_limit: "Limit reached",
    status_unavailable: "Unavailable",
    status_unknown: "Not checked yet",
    problem_cli_not_found: "the agent's CLI was not found on this computer",
    problem_cli_path_missing: "the CLI path in the settings no longer exists",
    problem_not_signed_in: "press Sign in to log in to the agent",
    problem_key_missing: "no key is stored",
    problem_key_address: "the key was entered for another address",
    problem_unreachable: "the address does not answer",
    problem_bad_key: "the key was refused",
    problem_funds: "the account has run out of funds",
    problem_model: "the provider does not know the model",
    problem_rate: "too many requests",
    problem_server: "the provider's server failed",
    problem_tls: "the secure connection failed",
    problem_not_api: "the address does not look like an API",
    problem_other: "see the engine log",
    resumes: "until {time}",
    check: "Check",
    checking: "Checking…",
    check_ok: "Works · {ms} ms",
    check_failed_status: "Check failed: {what} (HTTP {status})",
    check_failed: "Check failed: {what}",
    make_default: "Make default",
    edit: "Edit",
    delete: "Delete",
    delete_question: "Delete “{name}”?",
    delete_counting: "Counting what uses it…",
    delete_uses: "{sessions} sessions and {tasks} scheduled tasks use it; they will not start until moved.",
    delete_unused: "Nothing uses it. Its key is removed too.",
    delete_confirm: "Delete",
    keep: "Keep",
    add: "Add",
    add_title: "Custom provider",
    add_hint: "An Anthropic-compatible API with your own key",
    form_new: "New provider",
    form_edit: "Edit “{name}”",
    field_name: "Name",
    field_name_placeholder: "For example, Office relay",
    field_url: "API address",
    field_url_hint: "https, or http to this computer",
    field_key: "Key",
    field_key_hint: "Stored in Windows Credential Manager",
    field_key_placeholder: "Paste the key",
    field_key_stored: "Stored. Leave empty to keep it",
    field_models: "Models",
    field_models_hint: "Comma separated; the first is the default",
    field_models_placeholder: "model-large, model-small",
    agent: "Agent",
    warning: "Programs run by the project can read the key.",
    save: "Save",
    saving: "Saving…",
    check_draft: "Check",
    cancel: "Cancel",
    form_keys: "Enter to save",
    need_name: "Give it a name",
    name_too_long: "The name is too long",
    need_url: "Give the API address",
    url_scheme: "The address starts with https://",
    url_insecure: "Plain http works only for this computer (localhost, 127.0.0.1); use https",
    url_secret: "The address may not hold a key; use the key field",
    need_key: "A new provider needs a key",
    need_models: "Name at least one model",
    too_many_models: "Too many models",
    refused_changed: "It changed elsewhere. Close the form and open it again.",
    refused_gone: "It was deleted elsewhere.",
    refused: "The engine refused: {reason}",
    refused_plain: "The engine refused the request.",
    failed_unavailable: "The engine is not reachable.",
    failed: "It did not work; see the engine log.",
    sign_in: "Sign in",
    sign_in_opened: "Finish signing in to {name} in the console window that opened, then press Check.",
    sign_in_failed: "Could not open a console. Run `{command}` in a terminal, then press Check.",
    sign_in_skipped: "Test run: no console opened for `{command}`.",
    acp_title: "Other agents (ACP)",
    acp_hint: "Added through “Other agent (ACP)” in a new session",
    acp_kind: "ACP agent",
    acp_unguarded: "Unguarded",
    acp_unguarded_hint: "may run commands past the outbox",
    acp_ready: "Found",
    acp_not_found: "Not found — its program is not on this computer",
    acp_not_allowed: "Not allowed — added without your word to run unchecked; it does not start",
    acp_unknown: "Not checked yet",
    remove: "Remove",
    remove_question: "Remove “{name}”?",
    remove_detail: "Its sessions stay and no longer start. The program itself is not touched.",
};

/// Russian.
pub const PROVIDERS_RU: ProvidersStrings = ProvidersStrings {
    title: "Провайдеры",
    hint: "Откуда берутся модели сессий; основной получают новые сессии",
    loading: "Читаю провайдеры…",
    unsupported: "Этот движок не знает провайдеров. Обновите Navak.",
    load_failed: "Не удалось прочитать провайдеры.",
    retry: "Ещё раз",
    default_mark: "Основной",
    runtime_claude: "Claude Code",
    runtime_codex: "Codex",
    builtin: "свой вход",
    custom: "свой ключ",
    no_key: "нет ключа",
    models: "моделей: {count}",
    status_connected: "Подключён",
    status_not_installed: "Не установлен",
    status_signed_out: "Нет входа",
    status_limit: "Лимит исчерпан",
    status_unavailable: "Недоступен",
    status_unknown: "Ещё не проверен",
    problem_cli_not_found: "программа агента не найдена на этом компьютере",
    problem_cli_path_missing: "путь к программе из настроек больше не существует",
    problem_not_signed_in: "нажмите «Войти», чтобы войти в агента",
    problem_key_missing: "ключ не сохранён",
    problem_key_address: "ключ введён для другого адреса",
    problem_unreachable: "адрес не отвечает",
    problem_bad_key: "ключ не принят",
    problem_funds: "на счёте кончились деньги",
    problem_model: "провайдер не знает модель",
    problem_rate: "слишком много запросов",
    problem_server: "сбой на сервере провайдера",
    problem_tls: "не удалось защищённое соединение",
    problem_not_api: "адрес не похож на API",
    problem_other: "подробности в журнале движка",
    resumes: "до {time}",
    check: "Проверить",
    checking: "Проверяю…",
    check_ok: "Работает · {ms} мс",
    check_failed_status: "Проверка не прошла: {what} (HTTP {status})",
    check_failed: "Проверка не прошла: {what}",
    make_default: "Сделать основным",
    edit: "Изменить",
    delete: "Удалить",
    delete_question: "Удалить «{name}»?",
    delete_counting: "Считаю, что его использует…",
    delete_uses: "Его используют сессий: {sessions}, задач по расписанию: {tasks}; они не запустятся, пока их не перенесут.",
    delete_unused: "Его ничто не использует. Ключ тоже удалится.",
    delete_confirm: "Удалить",
    keep: "Оставить",
    add: "Добавить",
    add_title: "Свой провайдер",
    add_hint: "API, совместимый с Anthropic, со своим ключом",
    form_new: "Новый провайдер",
    form_edit: "Изменить «{name}»",
    field_name: "Название",
    field_name_placeholder: "Например, Офисный шлюз",
    field_url: "Адрес API",
    field_url_hint: "https или http к этому компьютеру",
    field_key: "Ключ",
    field_key_hint: "Хранится в диспетчере учётных данных Windows",
    field_key_placeholder: "Вставьте ключ",
    field_key_stored: "Сохранён. Оставьте пустым, чтобы не менять",
    field_models: "Модели",
    field_models_hint: "Через запятую; первая — по умолчанию",
    field_models_placeholder: "model-large, model-small",
    agent: "Агент",
    warning: "Программы проекта могут прочитать ключ.",
    save: "Сохранить",
    saving: "Сохраняю…",
    check_draft: "Проверить",
    cancel: "Отмена",
    form_keys: "Enter — сохранить",
    need_name: "Дайте название",
    name_too_long: "Слишком длинное название",
    need_url: "Укажите адрес API",
    url_scheme: "Адрес начинается с https://",
    url_insecure: "http — только к этому компьютеру (localhost, 127.0.0.1); для остальных https",
    url_secret: "В адресе не должно быть ключа; для него есть своё поле",
    need_key: "Новому провайдеру нужен ключ",
    need_models: "Укажите хотя бы одну модель",
    too_many_models: "Слишком много моделей",
    refused_changed: "Его изменили в другом месте. Закройте форму и откройте снова.",
    refused_gone: "Его удалили в другом месте.",
    refused: "Движок отказал: {reason}",
    refused_plain: "Движок отказал.",
    failed_unavailable: "Движок недоступен.",
    failed: "Не получилось; подробности в журнале движка.",
    sign_in: "Войти",
    sign_in_opened: "Завершите вход в {name} в открывшемся окне консоли, затем нажмите «Проверить».",
    sign_in_failed: "Не удалось открыть консоль. Выполните `{command}` в терминале и нажмите «Проверить».",
    sign_in_skipped: "Тестовый запуск: консоль для `{command}` не открыта.",
    acp_title: "Другие агенты (ACP)",
    acp_hint: "Добавлены через «Другой агент (ACP)» в новой сессии",
    acp_kind: "Агент ACP",
    acp_unguarded: "Без проверки",
    acp_unguarded_hint: "может запускать команды мимо «Исходящих»",
    acp_ready: "Найден",
    acp_not_found: "Не найден — его программы нет на этом компьютере",
    acp_not_allowed: "Не разрешён — добавлен без вашего согласия на запуск без проверки; не запускается",
    acp_unknown: "Ещё не проверен",
    remove: "Убрать",
    remove_question: "Убрать «{name}»?",
    remove_detail: "Его сессии останутся, но запускаться не будут. Саму программу это не трогает.",
};
