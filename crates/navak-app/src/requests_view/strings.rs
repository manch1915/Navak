//! Strings of the request cards, in both languages. Part of
//! [`crate::i18n::Strings`] (its `requests` table).

/// Strings of the request cards.
#[derive(Debug)]
pub struct RequestStrings {
    /// Kind of a permission request, over the card.
    pub permission: &'static str,
    /// Kind of a plan to approve.
    pub plan: &'static str,
    /// Kind of a question.
    pub question: &'static str,
    /// How long the request waits: `{time}` is `m:ss`.
    pub waiting: &'static str,
    /// The shown request among the session's: `{n}` of `{total}`.
    pub position: &'static str,
    /// Label of a command.
    pub command: &'static str,
    /// Label of a path.
    pub path: &'static str,
    /// Label of a web address.
    pub url: &'static str,
    /// Label of a search pattern.
    pub pattern: &'static str,
    /// Label of the tool's raw input.
    pub input: &'static str,
    /// Label of a call's description (`description`).
    pub field_description: &'static str,
    /// Label of the text a file gets (`content`).
    pub field_content: &'static str,
    /// Label of the text an edit replaces (`old_string`).
    pub field_old: &'static str,
    /// Label of the text an edit puts in (`new_string`).
    pub field_new: &'static str,
    /// The input did not come with the request, so allowing is off: `{size}`.
    pub input_left_out: &'static str,
    /// The input is past the most the card shows, so allowing is off.
    pub input_too_long: &'static str,
    /// The left-out input is being read from the engine: `{size}`.
    pub input_loading: &'static str,
    /// The engine hands the input out only up to 1 MB: `{size}`.
    pub input_over_limit: &'static str,
    /// The engine is too old to hand the input out: `{size}`.
    pub input_old_engine: &'static str,
    /// No link to the engine to read the input: `{size}`.
    pub input_no_link: &'static str,
    /// The request closed while its input was being read.
    pub input_closed: &'static str,
    /// The engine did not give the input: `{size}`.
    pub input_failed: &'static str,
    /// How much input the viewer holds: `{lines}` lines, `{size}`.
    pub input_size: &'static str,
    /// Label of an edit's diff.
    pub edit: &'static str,
    /// Label of the text an edit replaces, in hunk `{n}`.
    pub before: &'static str,
    /// Label of the text an edit puts in, in hunk `{n}`.
    pub after: &'static str,
    /// The agent's reason for asking.
    pub reason: &'static str,
    /// Allow this call.
    pub allow: &'static str,
    /// Allow for this session.
    pub allow_session: &'static str,
    /// Allow and remember.
    pub allow_always: &'static str,
    /// Refuse.
    pub deny: &'static str,
    /// Refuse and stop the turn.
    pub cancel: &'static str,
    /// Approve a plan.
    pub approve: &'static str,
    /// What "for this session" allows, before the rule.
    pub session_rule: &'static str,
    /// What "always" writes: `{place}` is a destination below.
    pub always_rule: &'static str,
    /// Destination: this project on this machine.
    pub place_local: &'static str,
    /// Destination: the shared project settings.
    pub place_project: &'static str,
    /// Destination: every project of the user.
    pub place_user: &'static str,
    /// Placeholder of the refusal's reason.
    pub reason_placeholder: &'static str,
    /// How to reach the card from elsewhere: `{key}`.
    pub to_card: &'static str,
    /// The card has just appeared and does not take presses yet.
    pub arming: &'static str,
    /// An answer is on its way.
    pub answering: &'static str,
    /// The card waits for the engine to say the request is still open.
    pub confirming: &'static str,
    /// The agent withdrew the request.
    pub withdrawn: &'static str,
    /// The turn stopped.
    pub turn_stopped: &'static str,
    /// The agent's process ended.
    pub process_ended: &'static str,
    /// Someone else answered first.
    pub answered_elsewhere: &'static str,
    /// The engine refused the answer: `{reason}`.
    pub refused: &'static str,
    /// The answer may not have arrived.
    pub unsure: &'static str,
    /// Title of a question card.
    pub question_title: &'static str,
    /// The free answer of a question.
    pub other: &'static str,
    /// Placeholder of the free answer.
    pub other_placeholder: &'static str,
    /// Keys of a question card.
    pub question_keys: &'static str,
    /// The questions cannot be shown (malformed); refuse or answer elsewhere.
    pub question_broken: &'static str,
    /// Requests waiting in every session, for the status bar: `{n}`.
    pub pending: &'static str,
    /// A row's line while its agent waits for a permission.
    pub row_permission: &'static str,
    /// A row's line while its agent waits for an answer.
    pub row_question: &'static str,
    /// Title of a refused answer.
    pub failed_answer: &'static str,
    /// What "remember" keeps a rule for; `{covers}`.
    pub remember_title: &'static str,
    /// A command's program and subcommand.
    pub remember_command: &'static str,
    /// One file; `{path}`.
    pub remember_file: &'static str,
    /// One MCP tool; `{tool}`.
    pub remember_mcp: &'static str,
    /// What is never remembered, and where the rule is seen.
    pub remember_note: &'static str,
    /// Allow and remember for this session.
    pub remember_allow_session: &'static str,
    /// Allow and remember for this project.
    pub remember_allow_project: &'static str,
    /// Refuse and remember for this session.
    pub remember_deny_session: &'static str,
    /// Refuse and remember for this project.
    pub remember_deny_project: &'static str,
    /// The engine would not remember this request; it is still open.
    pub remember_refused: &'static str,
    /// The question over a permission card; `{tool}` is what it would run.
    pub permission_question: &'static str,
    /// The question over a plan card.
    pub plan_question: &'static str,
    /// Since when the request waits, on the clock: `{time}`.
    pub waiting_since: &'static str,
    /// The button that opens the reason field, to refuse with words.
    pub reason_button: &'static str,
    /// Part of the shown input is masked as secrets: `{n}` places, by number.
    pub masked_note: [&'static str; 3],
    /// After the first press of a lasting answer: `{key}` again keeps `{rule}`.
    pub confirm_again: &'static str,
}

/// English.
pub const REQUESTS_EN: RequestStrings = RequestStrings {
    permission: "Permission",
    plan: "Plan",
    question: "Question",
    waiting: "waiting {time}",
    position: "{n} of {total}",
    command: "Command",
    path: "Path",
    url: "Address",
    pattern: "Search",
    input: "Input",
    field_description: "Description",
    field_content: "Content",
    field_old: "Text to replace",
    field_new: "Replacement",
    input_left_out: "The input is too large to show ({size}), so it cannot be allowed here. Deny, or stop the turn.",
    input_too_long: "The input is over 1 MB, more than the card shows, so it cannot be allowed here. Deny, or stop the turn.",
    input_loading: "Loading the input ({size})… Allowing turns on once it is shown.",
    input_over_limit: "The input ({size}) is over 1 MB, more than the engine hands out, so it cannot be allowed here. Deny, or stop the turn.",
    input_old_engine: "This engine version cannot hand out an input this large ({size}); update the engine to allow it here. Deny, or stop the turn.",
    input_no_link: "No link to the engine to get the input ({size}); it is asked for again once the link is back. Deny, or stop the turn.",
    input_closed: "The request closed while its input was loading; waiting for the engine to confirm.",
    input_failed: "The engine did not give the input ({size}), so it cannot be allowed here. Deny, or stop the turn.",
    input_size: "Input: {lines} lines, {size} · scrolls",
    edit: "Edit",
    before: "Before, part {n}",
    after: "After, part {n}",
    reason: "Why the agent asks",
    allow: "Allow",
    allow_session: "For this session",
    allow_always: "Always",
    deny: "Deny",
    cancel: "Stop the turn",
    approve: "Approve",
    session_rule: "“For this session” allows until the session’s process ends:",
    always_rule: "“Always” writes to {place}:",
    place_local: "this project’s settings on this machine",
    place_project: "the project’s shared settings",
    place_user: "your settings for every project",
    reason_placeholder: "Why not: the agent reads it (optional)",
    to_card: "{key}: to the request",
    arming: "Buttons turn on in a moment",
    answering: "Sending the answer…",
    confirming: "Checking with the engine that the request still waits…",
    withdrawn: "The agent withdrew the request.",
    turn_stopped: "The turn stopped; the request closed.",
    process_ended: "The agent’s process ended; the request closed.",
    answered_elsewhere: "Already answered elsewhere.",
    refused: "The answer was not taken: {reason}",
    unsure: "The link broke: the answer may not have arrived. Checking when it is back.",
    question_title: "The agent asks",
    other: "Other",
    other_placeholder: "Your own answer",
    question_keys: "Enter: next or answer · digits: options · Esc: back to the field",
    question_broken: "The questions cannot be shown. Deny, or answer in the agent’s CLI.",
    pending: "Waiting for you: {n}",
    row_permission: "Waits for your permission",
    row_question: "Asks you a question",
    failed_answer: "The answer did not go",
    remember_title: "Remember in Navak's rules: {covers}",
    remember_command: "this program with the same subcommand (up to two words) as the command above; other subcommands still ask",
    remember_file: "this file only: {path}",
    remember_mcp: "this MCP tool only: {tool}",
    remember_note: "Commands that leave the machine and commands Navak cannot read are never remembered. The rule shows in the Tool rules panel (Ctrl+Shift+R), where it can be changed or deleted.",
    remember_allow_session: "Always allow in this session",
    remember_allow_project: "Always allow in this project",
    remember_deny_session: "Always refuse in this session",
    remember_deny_project: "Always refuse in this project",
    remember_refused: "Navak cannot remember this call: it leaves the machine, Navak cannot read it, or the rule would allow more than this call. Nothing was sent to the agent; answer it without remembering.",
    permission_question: "Allow {tool}?",
    plan_question: "Approve the plan?",
    waiting_since: "waiting since {time}",
    reason_button: "Refuse with a reason",
    masked_note: [
        "Part of the input is hidden: {n} place",
        "Part of the input is hidden: {n} places",
        "Part of the input is hidden: {n} places",
    ],
    confirm_again: "Press {key} again to keep the rule: {rule}",
};

/// Russian.
pub const REQUESTS_RU: RequestStrings = RequestStrings {
    permission: "Разрешение",
    plan: "План",
    question: "Вопрос",
    waiting: "ждёт {time}",
    position: "{n} из {total}",
    command: "Команда",
    path: "Путь",
    url: "Адрес",
    pattern: "Поиск",
    input: "Вход",
    field_description: "Описание",
    field_content: "Содержимое",
    field_old: "Что заменить",
    field_new: "На что заменить",
    input_left_out: "Вход слишком большой, чтобы показать ({size}), поэтому разрешить здесь нельзя. Запрети или останови ход.",
    input_too_long: "Вход больше 1 МБ — больше, чем показывает карточка, поэтому разрешить здесь нельзя. Запрети или останови ход.",
    input_loading: "Загружаю вход ({size})… Разрешить можно будет, когда он появится.",
    input_over_limit: "Вход ({size}) больше 1 МБ — больше, чем отдаёт движок, поэтому разрешить здесь нельзя. Запрети или останови ход.",
    input_old_engine: "Эта версия движка не умеет отдавать такой большой вход ({size}); обнови движок, чтобы разрешать здесь. Запрети или останови ход.",
    input_no_link: "Нет связи с движком, вход ({size}) не получен; запрошу снова, когда связь вернётся. Запрети или останови ход.",
    input_closed: "Запрос закрылся, пока загружался вход; жду подтверждения от движка.",
    input_failed: "Движок не отдал вход ({size}), поэтому разрешить здесь нельзя. Запрети или останови ход.",
    input_size: "Вход: строк {lines}, {size} · листается",
    edit: "Правка",
    before: "Было, часть {n}",
    after: "Стало, часть {n}",
    reason: "Почему агент спрашивает",
    allow: "Разрешить",
    allow_session: "В этой сессии",
    allow_always: "Всегда",
    deny: "Запретить",
    cancel: "Остановить ход",
    approve: "Одобрить",
    session_rule: "«В этой сессии» разрешит до конца процесса сессии:",
    always_rule: "«Всегда» запишет в {place}:",
    place_local: "настройки проекта на этой машине",
    place_project: "общие настройки проекта",
    place_user: "твои настройки для всех проектов",
    reason_placeholder: "Почему нет — агент прочтёт (необязательно)",
    to_card: "{key} — к запросу",
    arming: "Кнопки включатся через мгновение",
    answering: "Отправляю ответ…",
    confirming: "Сверяюсь с движком, что запрос ещё ждёт…",
    withdrawn: "Агент отозвал запрос сам.",
    turn_stopped: "Ход остановлен, запрос закрыт.",
    process_ended: "Процесс агента завершился, запрос закрыт.",
    answered_elsewhere: "На запрос уже ответили в другом месте.",
    refused: "Ответ не принят: {reason}",
    unsure: "Связь прервалась: ответ мог не дойти. Проверю, когда она вернётся.",
    question_title: "Агент спрашивает",
    other: "Другое",
    other_placeholder: "Свой ответ",
    question_keys: "Enter — дальше или ответить · цифры — варианты · Esc — к полю ввода",
    question_broken: "Вопросы не удаётся показать. Запрети или ответь в CLI агента.",
    pending: "Ждут ответа: {n}",
    row_permission: "Ждёт разрешения",
    row_question: "Задаёт вопрос",
    failed_answer: "Ответ не отправлен",
    remember_title: "Запомнить в правилах Navak: {covers}",
    remember_command: "эта программа с той же подкомандой (до двух слов), что в команде выше; другие подкоманды по-прежнему спрашиваются",
    remember_file: "только этот файл: {path}",
    remember_mcp: "только этот инструмент MCP: {tool}",
    remember_note: "Команды, которые уходят с машины, и команды, которые Navak не разобрал, не запоминаются. Правило появится в панели «Правила инструментов» (Ctrl+Shift+R), там его можно изменить или удалить.",
    remember_allow_session: "Всегда разрешать в этой сессии",
    remember_allow_project: "Всегда разрешать в этом проекте",
    remember_deny_session: "Всегда запрещать в этой сессии",
    remember_deny_project: "Всегда запрещать в этом проекте",
    remember_refused: "Navak не может запомнить этот вызов: он уходит с машины, Navak не разобрал его, или правило разрешило бы больше, чем этот вызов. Агенту ничего не ушло; ответьте без запоминания.",
    permission_question: "Разрешить {tool}?",
    plan_question: "Утвердить план?",
    waiting_since: "ждёт с {time}",
    reason_button: "Отказать с причиной",
    masked_note: [
        "Часть ввода скрыта: {n} место",
        "Часть ввода скрыта: {n} места",
        "Часть ввода скрыта: {n} мест",
    ],
    confirm_again: "Ещё раз {key} — записать правило: {rule}",
};

#[cfg(test)]
mod tests {
    use super::*;

    fn all(s: &RequestStrings) -> Vec<&'static str> {
        vec![
            s.permission,
            s.plan,
            s.question,
            s.waiting,
            s.position,
            s.command,
            s.path,
            s.url,
            s.pattern,
            s.input,
            s.field_description,
            s.field_content,
            s.field_old,
            s.field_new,
            s.input_left_out,
            s.input_too_long,
            s.input_loading,
            s.input_over_limit,
            s.input_old_engine,
            s.input_no_link,
            s.input_closed,
            s.input_failed,
            s.input_size,
            s.before,
            s.after,
            s.edit,
            s.reason,
            s.allow,
            s.allow_session,
            s.allow_always,
            s.deny,
            s.cancel,
            s.approve,
            s.session_rule,
            s.always_rule,
            s.place_local,
            s.place_project,
            s.place_user,
            s.reason_placeholder,
            s.to_card,
            s.arming,
            s.answering,
            s.confirming,
            s.withdrawn,
            s.turn_stopped,
            s.process_ended,
            s.answered_elsewhere,
            s.refused,
            s.unsure,
            s.question_title,
            s.other,
            s.other_placeholder,
            s.question_keys,
            s.question_broken,
            s.pending,
            s.row_permission,
            s.row_question,
            s.failed_answer,
            s.permission_question,
            s.plan_question,
            s.waiting_since,
            s.reason_button,
            s.confirm_again,
            s.masked_note[0],
            s.masked_note[1],
            s.masked_note[2],
        ]
    }

    #[test]
    fn both_languages_are_filled_translated_and_keep_their_placeholders() {
        let (en, ru) = (all(&REQUESTS_EN), all(&REQUESTS_RU));
        for (en, ru) in en.iter().zip(&ru) {
            assert!(!en.is_empty() && !ru.is_empty());
            assert_ne!(en, ru, "{en} is not translated");
            for mark in [
                "{time}", "{n}", "{total}", "{size}", "{lines}", "{place}", "{key}", "{reason}",
                "{tool}", "{rule}",
            ] {
                assert_eq!(en.contains(mark), ru.contains(mark), "{en} / {ru}: {mark}");
            }
        }
    }
}
