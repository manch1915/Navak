//! Strings of the handoff dialog and of the «handed over from» link, in
//! both languages. They reach the views through
//! [`crate::i18n::Strings::handoff`].

/// Strings of the handoff.
#[derive(Debug)]
pub struct HandoffStrings {
    /// The dialog's title.
    pub title: &'static str,
    /// The palette's prompt over the agents: `{title}` of the session.
    pub choose_agent: &'static str,
    /// The agent the session runs now: still possible, a fresh start.
    pub same_agent: &'static str,
    /// Only one destination is connected.
    pub only_provider: &'static str,
    /// Waiting for the summary: `{agent}`.
    pub preparing: &'static str,
    /// Over the field.
    pub heading: &'static str,
    /// The summary was cut to the engine's limit.
    pub truncated: &'static str,
    /// Values like secrets were replaced: `{n}`.
    pub redacted: &'static str,
    /// Where the old agent's whole history is: `{path}`.
    pub history: &'static str,
    /// The new session shares the folder.
    pub same_folder: &'static str,
    /// The button: `{agent}`.
    pub confirm: &'static str,
    /// The create is under way.
    pub sending: &'static str,
    /// The button after an answer that never came.
    pub repeat: &'static str,
    /// The button that closes the dialog.
    pub cancel: &'static str,
    /// The summary did not come: `{reason}`.
    pub preview_failed: &'static str,
    /// Button: ask for the summary again.
    pub retry: &'static str,
    /// Not handed over: `{reason}`.
    pub create_failed: &'static str,
    /// No answer came.
    pub unsure: &'static str,
    /// An earlier create of this dialog went through with another text.
    pub conflict: &'static str,
    /// Nothing to send.
    pub empty: &'static str,
    /// Longer than the engine takes.
    pub too_long: &'static str,
    /// The keys of the dialog.
    pub keys: &'static str,
    /// The header of a session taken over: `{title}` of the old one.
    pub handed_from: &'static str,
    /// Tooltip of that link.
    pub open_source: &'static str,
    /// The field's name for screen readers.
    pub field: &'static str,
    /// The text holds values that look like secrets.
    pub secret_warning: &'static str,
    /// The button over that warning.
    pub secret_confirm: &'static str,
    /// The edited text is being checked for secrets.
    pub checking: &'static str,
}

/// English.
pub const HANDOFF_EN: HandoffStrings = HandoffStrings {
    only_provider: "Only connected provider",
    title: "Hand the session over to another agent",
    choose_agent: "Hand «{title}» over to…",
    same_agent: "The same agent: a fresh conversation",
    preparing: "Building the summary for {agent}…",
    heading: "The summary becomes the first message of the new session. You may edit it.",
    truncated: "The summary was cut to 32 KB",
    redacted: "Values that look like secrets were replaced with [redacted]: {n}",
    history: "The old agent's whole history: {path}",
    same_folder: "The new session works in the same folder. Do not go on with both at once",
    confirm: "Hand over to {agent}",
    sending: "Handing over…",
    repeat: "Repeat",
    cancel: "Cancel",
    preview_failed: "The summary did not come: {reason}",
    retry: "Try again",
    create_failed: "Not handed over: {reason}",
    unsure: "No answer came: the session may exist. «Repeat» sends the same text and makes no second one",
    conflict: "An earlier press already handed it over with the text before your edit: the new session is in the list",
    empty: "The summary is empty",
    too_long: "The summary is longer than 64 KB",
    keys: "Ctrl+Enter hand over · Esc cancel",
    handed_from: "handed over from «{title}»",
    open_source: "Open the session it took over from",
    field: "Summary for the new agent",
    secret_warning: "The text holds something that looks like a key, token or password. It goes to the agent as it is: take it out, or press again to hand it over anyway",
    secret_confirm: "Hand over with it anyway",
    checking: "Checking the edited text for secrets…",
};

/// Russian.
pub const HANDOFF_RU: HandoffStrings = HandoffStrings {
    only_provider: "Единственный подключённый провайдер",
    title: "Передать сессию другому агенту",
    choose_agent: "Кому передать «{title}»?",
    same_agent: "Тот же агент: новая беседа с чистого листа",
    preparing: "Собираю сводку для {agent}…",
    heading: "Сводка станет первым сообщением новой сессии. Её можно править.",
    truncated: "Сводка сокращена до 32 КБ",
    redacted: "Похожее на секреты заменено на [redacted]: {n}",
    history: "Вся история прежнего агента: {path}",
    same_folder: "Новая сессия работает в той же папке. Не продолжайте обе сразу",
    confirm: "Передать {agent}",
    sending: "Передаю…",
    repeat: "Повторить",
    cancel: "Отмена",
    preview_failed: "Сводка не пришла: {reason}",
    retry: "Ещё раз",
    create_failed: "Не передано: {reason}",
    unsure: "Ответ не пришёл: сессия могла создаться. «Повторить» отправит тот же текст и вторую не создаст",
    conflict: "Предыдущее нажатие уже передало сессию с текстом до правки: новая сессия есть в списке",
    empty: "Сводка пустая",
    too_long: "Сводка длиннее 64 КБ",
    keys: "Ctrl+Enter — передать · Esc — отмена",
    handed_from: "передано из «{title}»",
    open_source: "Открыть сессию, из которой передано",
    field: "Сводка для нового агента",
    secret_warning: "В тексте есть похожее на ключ, токен или пароль. Агент получит его как есть: уберите или нажмите ещё раз, чтобы всё равно передать",
    secret_confirm: "Всё равно передать",
    checking: "Проверяю правленый текст на секреты…",
};
