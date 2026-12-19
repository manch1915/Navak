//! Strings of the outbox panel, in both languages. They reach the views
//! through [`crate::i18n::Strings::outbox`].

/// Strings of the outbox.
#[derive(Debug)]
pub struct OutboxStrings {
    /// The panel's title and name for screen readers.
    pub title: &'static str,
    /// The status bar's counter: `{n}` entries wait.
    pub counter: &'static str,
    /// The status bar's counter when more wait than were read: `{n}`.
    pub counter_more: &'static str,
    /// Heading of the waiting entries: `{n}`.
    pub pending_heading: &'static str,
    /// Heading of the journal.
    pub journal_heading: &'static str,
    /// The lists are being read.
    pub loading: &'static str,
    /// Nothing waits and the journal is empty.
    pub empty: &'static str,
    /// The next page.
    pub more: &'static str,
    /// The engine has no outbox.
    pub unsupported: &'static str,
    /// Classes of action, in the order of [`super::view::CLASSES`].
    pub classes: [&'static str; 9],
    /// The link to the uploaded version.
    pub published_link: &'static str,
    /// Copy the resulting URL.
    pub copy_link: &'static str,
    /// Exact byte count of an upload.
    pub upload_bytes: &'static str,
    /// A short excerpt of the reviewed file.
    pub file_preview: &'static str,
    /// Approve the selected file version for publication.
    pub publish_version: &'static str,
    /// A class this build has no words for: `{class}`.
    pub class_other: &'static str,
    /// Label: who or what it goes to.
    pub recipient: &'static str,
    /// Label: the folder a command runs in.
    pub cwd: &'static str,
    /// Label: what goes out.
    pub text: &'static str,
    /// The size of the text: `{n}` bytes, `{lines}` lines.
    pub size: &'static str,
    /// Label: the translation, which is never sent.
    pub translation: &'static str,
    /// Mark: the owner changed the text: `{n}` times.
    pub edited: &'static str,
    /// Where the text came from, in the order of [`super::view::source_index`].
    pub sources: [&'static str; 6],
    /// The session it came from: `{id}`.
    pub session: &'static str,
    /// The button that opens that session.
    pub go_to_session: &'static str,
    /// States, in the order of [`super::view::state_index`].
    pub states: [&'static str; 22],
    /// «Send».
    pub send: &'static str,
    /// «Send» after a decision that got no answer.
    pub send_repeat: &'static str,
    /// Asks for the second press.
    pub confirm: &'static str,
    /// A decision went; no answer yet.
    pub deciding: &'static str,
    /// «Edit».
    pub edit: &'static str,
    /// «Save» the edit.
    pub save: &'static str,
    /// The edit is being saved.
    pub saving: &'static str,
    /// Leave the edit.
    pub cancel: &'static str,
    /// What the edit does to a confirmation and a translation.
    pub edit_note: &'static str,
    /// «Reject».
    pub reject: &'static str,
    /// Heading of the entry's log.
    pub log: &'static str,
    /// The log is being read.
    pub log_loading: &'static str,
    /// Steps of the log, in the order of [`super::view::step_index`].
    pub steps: [&'static str; 11],
    /// Who took a step in the outbox.
    pub actors: [&'static str; 4],
    /// How long ago: `{age}`.
    pub ago: &'static str,
    /// The engine is older than 1.21.
    pub err_unsupported: &'static str,
    /// No such entry.
    pub err_gone: &'static str,
    /// `conflict` on an edit: the entry no longer waits.
    pub err_conflict: &'static str,
    /// `conflict` on a decision: the text changed after it was shown.
    pub err_changed: &'static str,
    /// `bad_request`.
    pub err_bad_request: &'static str,
    /// `too_large`, or an edit over the limit.
    pub err_too_large: &'static str,
    /// An edit left the text empty.
    pub err_empty: &'static str,
    /// A decision got no answer.
    pub err_unsure: &'static str,
    /// Another failure: `{reason}`.
    pub err_failed: &'static str,
    /// Keys under the list.
    pub keys: &'static str,
    /// Name of the list for screen readers.
    pub list_label: &'static str,
    /// Heading of what came of an approved entry.
    pub outcome_heading: &'static str,
    /// Approved; the engine has not started it yet.
    pub approved_note: &'static str,
    /// The engine is running it now.
    pub sending_note: &'static str,
    /// How it was checked, in the order of [`super::outcome::check_index`].
    pub checks: [&'static str; 8],
    /// What to do after a failure, in the order of [`super::outcome::advice_index`].
    pub advice: [&'static str; 17],
    /// Nothing was started.
    pub nothing_ran: &'static str,
    /// The exit code: `{code}`.
    pub exit_code: &'static str,
    /// The command was stopped before it ended.
    pub stopped: &'static str,
    /// How long it took: `{s}` seconds.
    pub took: &'static str,
    /// The decimal separator of `{s}`.
    pub decimal: &'static str,
    /// Unfolds the output.
    pub output_show: &'static str,
    /// Folds the output.
    pub output_hide: &'static str,
    /// Name of the output for screen readers.
    pub output_label: &'static str,
    /// Only the end of the output was kept.
    pub output_cut: &'static str,
    /// The command printed nothing.
    pub output_empty: &'static str,
    /// «Send again» on a failed entry.
    pub retry: &'static str,
    /// «Send again» after a retry that got no answer.
    pub retry_repeat: &'static str,
    /// What «Send again» does, under the button.
    pub retry_note: &'static str,
    /// A retry went; no answer yet.
    pub retrying: &'static str,
    /// The question before a retry of an entry that may have left.
    pub retry_question: &'static str,
    /// What the engine does before a push is sent again.
    pub retry_push_check: &'static str,
    /// The button that answers the question and sends.
    pub retry_confirm: &'static str,
    /// A retry got no answer.
    pub err_retry_unsure: &'static str,
    /// `conflict` on a retry.
    pub err_retry_conflict: &'static str,
    /// `already_done` on a retry.
    pub err_already_retried: &'static str,
    /// `confirmation_required` where no question could be shown.
    pub err_confirmation: &'static str,
    /// The engine is older than 1.28 and cannot retry.
    pub err_retry_unsupported: &'static str,
    /// Kinds of a call of an MCP tool, in the order of [`super::mcp::kind_text`].
    pub mcp_kinds: [&'static str; 5],
    /// The server and tool of a call: `{server}`, `{words}`, `{tool}`.
    pub mcp_call: &'static str,
    /// Labels of the known arguments, in the order of [`super::mcp::role_text`].
    pub mcp_roles: [&'static str; 7],
    /// Mark of a masked value.
    pub mcp_hidden: &'static str,
    /// The classifier does not know the tool.
    pub mcp_unknown_tool: &'static str,
    /// The arguments are not a JSON object.
    pub mcp_args_raw: &'static str,
    /// The call has no arguments.
    pub mcp_no_args: &'static str,
    /// Approve a letter: `{to}`.
    pub send_mail: &'static str,
    /// Approve a letter with no recipient read.
    pub send_mail_bare: &'static str,
    /// Approve a message: `{to}`.
    pub send_message: &'static str,
    /// Approve a message with no recipient read.
    pub send_message_bare: &'static str,
    /// Approve a post: `{tool}`.
    pub send_post: &'static str,
    /// Approve any other call: `{tool}`, `{server}`.
    pub send_call: &'static str,
    /// «Edit as JSON».
    pub edit_json: &'static str,
    /// What an edit of a call does.
    pub edit_note_mcp: &'static str,
    /// The edit of a call is not JSON: `{line}`, `{column}`.
    pub err_mcp_not_json: &'static str,
    /// The edit of a call is not an object.
    pub err_mcp_not_object: &'static str,
    /// A masked value was changed: `{key}`.
    pub err_mcp_masked: &'static str,
    /// A field that cannot be changed in place: `{key}`.
    pub err_mcp_not_editable: &'static str,
    /// The engine refused an edit of a call (`bad_request`).
    pub err_mcp_refused: &'static str,
    /// An edit cannot safely represent a newly hidden field.
    pub err_hidden_edit: &'static str,
    /// The id of what was sent: `{id}`.
    pub sent_id: &'static str,
    /// Copies that id.
    pub copy_sent_id: &'static str,
    /// The server answered.
    pub answered: &'static str,
    /// The call went; no answer came.
    pub no_answer: &'static str,
    /// Name of the server's answer for screen readers.
    pub output_label_mcp: &'static str,
    /// The server answered with nothing.
    pub output_empty_mcp: &'static str,
    /// The question before a retry of a call that may have left.
    pub retry_question_mcp: &'static str,
    /// What «Send again» does for a call.
    pub retry_note_mcp: &'static str,
}

/// English.
pub const OUTBOX_EN: OutboxStrings = OutboxStrings {
    title: "Outbox",
    counter: "Outbox: {n}",
    counter_more: "Outbox: {n}+",
    pending_heading: "Waiting for your decision: {n}",
    journal_heading: "Journal",
    loading: "Reading the outbox…",
    empty: "Nothing waits to go out, and nothing has gone yet",
    more: "Show more",
    unsupported: "The engine is older than 1.21 and has no outbox. Update Navak and restart the engine",
    classes: [
        "git push",
        "Pull request",
        "Publication",
        "Deploy",
        "Message",
        "Unknown outward action",
        "Publish artifact",
        "Start project server",
        "Share server log with this session",
    ],
    published_link: "File link",
    copy_link: "Copy link",
    upload_bytes: "{n} bytes",
    file_preview: "File preview",
    publish_version: "Publish version",
    class_other: "Action «{class}»",
    recipient: "To / where",
    cwd: "Runs in",
    text: "What goes out",
    size: "{n} bytes · {lines} lines",
    translation: "Translation (never sent)",
    edited: "✎ Text changed by you ({n})",
    sources: [
        "Your own words",
        "Written by the agent",
        "Put together by the agent from a file",
        "Put together by the agent from a mail",
        "Put together by the agent from a web page",
        "Source unknown",
    ],
    session: "Session {id}",
    go_to_session: "Open the session",
    states: [
        "● Waiting for decision",
        "◐ Approved, not sent yet",
        "↑ Sending",
        "✓ Sent",
        "✗ Failed: the send went wrong",
        "! Interrupted: check by hand whether it went out",
        "✗ Failed: reason unknown",
        "⊘ Rejected",
        "⌛ Expired: waited over 7 days",
        "? Unknown state",
        "! Timed out and stopped: check by hand whether it went out",
        "✗ Not run: the command is no longer what was approved",
        "✗ Not run: its folder is gone",
        "✗ Not run: the shell of the command is unknown",
        "✗ Not run: its shell is not installed",
        "✗ Not run: Navak cannot send this kind yet",
        "! Ran, but the remote does not match: check by hand",
        "✗ Not sent: the tool changed or is gone",
        "✗ Not sent: the server is unavailable",
        "! Sent, no answer: check by hand whether it went out",
        "✗ Not run: the push did not pass the target check",
        "✗ Not run: a rule of yours denies it",
    ],
    send: "Send",
    send_repeat: "Send again (nothing goes twice)",
    confirm: "Press «Send» once more to send exactly what is shown",
    deciding: "The decision went to the engine…",
    edit: "Edit",
    save: "Save",
    saving: "Saving…",
    cancel: "Cancel",
    edit_note: "After saving, «Send» needs two presses again; the translation is dropped",
    reject: "Reject",
    log: "Log",
    log_loading: "Reading the log…",
    steps: [
        "created",
        "approved",
        "rejected",
        "expired",
        "text changed",
        "sending",
        "sent",
        "failed",
        "other step",
        "sent again (retry)",
        "postponed",
    ],
    actors: ["you", "engine", "someone else", "you via Telegram"],
    ago: "{age} ago",
    err_unsupported: "The engine is older than 1.21 and has no outbox. Update Navak and restart the engine",
    err_gone: "This entry is gone",
    err_conflict: "The entry was already decided, expired or changed. The card shows it as it is now",
    err_changed: "The text changed after it was shown: check it again. Nothing was sent",
    err_bad_request: "The engine did not accept the request",
    err_too_large: "The text is larger than 256 KB",
    err_empty: "The text cannot be empty",
    err_unsure: "No answer came: the decision may have gone through. Pressing again sends nothing twice",
    err_failed: "It did not go: {reason}",
    keys: "↑↓ choose · Esc close",
    list_label: "Outbox entries",
    outcome_heading: "Result",
    approved_note: "Approved: the engine is about to run it",
    sending_note: "Running the approved command…",
    checks: [
        "Checked: the remote branch now holds exactly what was pushed",
        "The remote branch does not hold what was pushed",
        "Checked by the exit code only",
        "Not checked",
        "Checked in a way this version of Navak does not know",
        "The server answered with the id of what it sent: look it up there to see it went once",
        "The server answered without an id of what it sent: only its answer was looked at",
        "The WebDAV server accepted this version",
    ],
    advice: [
        "The engine stopped while this ran. Check by hand whether it went out (for a push: the remote branch). Navak will not send it again",
        "Read the output below. If it should still go, ask the agent to run it again: it comes back here as a new entry",
        "It ran too long and was stopped. Check by hand whether it went out before asking the agent again",
        "Nothing ran. The text no longer reads as the action you approved: ask the agent again for the command you mean",
        "Nothing ran. The folder it runs in is gone: restore it or ask the agent to run it from another folder",
        "Nothing ran. Navak does not know which shell the command was written for: ask the agent to run it again",
        "Nothing ran. The shell of the command is not installed: install it or ask the agent for a command of another shell",
        "Nothing ran. Navak cannot send this kind of action yet: send it by hand if it should go",
        "The command reported success, but the remote branch is not what was pushed. Check by hand what is on the remote",
        "It did not go, for a reason this version of Navak does not know. Check by hand whether it went out; updating Navak may explain more",
        "Nothing was sent. The server under this name is now set up differently (another program, arguments or address), or the tool is gone or takes other arguments than when it was held: check the server, then send again or ask the agent anew",
        "Nothing was sent. The server could not be started or reached, or turned the call away: check it in the MCP panel, then send again",
        "The call went to the server, but no answer came: it may have gone out. Check where it goes (the mailbox, the chat) before sending again",
        "The server answered with an error; its answer is below. It may have done part of the work: check before sending again",
        "The server did not answer in time and the call was dropped: it may have gone out. Check where it goes before sending again",
        "Nothing ran. Navak did not send this; the reason is below. If the target of a push or a file the command sends changed, the card shows it as it is now: look at it, then retry if it should go",
        "Nothing ran. A rule of yours denies this action; the rule is named below. Change the rule first if it should go",
    ],
    nothing_ran: "Nothing was run",
    exit_code: "Exit code {code}",
    stopped: "Stopped before it finished",
    took: "Took {s} s",
    decimal: ".",
    output_show: "Show output",
    output_hide: "Hide output",
    output_label: "Command output",
    output_cut: "Only the end of the output is kept",
    output_empty: "The command printed nothing",
    retry: "Send again",
    retry_repeat: "Send again (nothing starts twice)",
    retry_note: "Runs exactly the text shown, the same way as the first time: the folder, the shell and the kind of action are checked again",
    retrying: "The retry went to the engine…",
    retry_question: "The first attempt may have gone out: the command ran, or may have run, before it failed. Sending again may send it twice. Check by hand first",
    retry_push_check: "For a push the engine first compares the remote branch: if it already holds what would go, nothing is pushed",
    retry_confirm: "I know it may have gone: send again",
    err_retry_unsure: "No answer came: the retry may have gone through. Pressing again starts nothing twice",
    err_retry_conflict: "The entry is no longer failed: it was sent again from another window or moved on. Nothing was started now. The card shows it as it is",
    err_already_retried: "The engine had already taken this retry: nothing was started a second time",
    err_confirmation: "The engine asks you to confirm that the first attempt may have gone out. Nothing changed",
    err_retry_unsupported: "The engine is older than 1.28 and cannot send a failed entry again. Update Navak and restart the engine",
    mcp_kinds: ["Email", "Message", "Post", "Unknown tool", "Tool call"],
    mcp_call: "Server «{server}» · tool «{words}» ({tool})",
    mcp_roles: [
        "To",
        "Copy",
        "Hidden copy",
        "Subject",
        "Channel",
        "Text",
        "Attachments",
    ],
    mcp_hidden: "Hidden: a secret. It is sent as it was and cannot be changed here",
    mcp_unknown_tool: "Navak does not know this tool: check what it does before sending",
    mcp_args_raw: "The arguments are not a JSON object; shown as they came",
    mcp_no_args: "The call has no arguments",
    send_mail: "Send the email to {to}",
    send_mail_bare: "Send the email",
    send_message: "Send the message to {to}",
    send_message_bare: "Send the message",
    send_post: "Publish with «{tool}»",
    send_call: "Call «{tool}» on «{server}»",
    edit_json: "Edit as JSON",
    edit_note_mcp: "Text fields change in place; hidden values stay as they are. After saving, «Send» needs two presses again",
    err_mcp_not_json: "This is not JSON: reading stopped at line {line}, column {column}. Nothing was sent",
    err_hidden_edit: "Hidden data cannot be edited here. Only visible fields can be saved.",
    err_mcp_not_object: "The arguments must be one JSON object in curly braces. Nothing was sent",
    err_mcp_masked: "The hidden value «{key}» was changed or moved. A secret cannot be changed here: leave it as shown or replace the whole value. Nothing was sent",
    err_mcp_not_editable: "«{key}» cannot be changed in place: use «Edit as JSON». Nothing was sent",
    err_mcp_refused: "The engine did not accept the arguments: a hidden value was changed, or they are not one JSON object. The entry is as it was",
    sent_id: "Sent, id: {id}",
    copy_sent_id: "Copy id",
    answered: "The server answered",
    no_answer: "Sent; no answer came",
    output_label_mcp: "The server's answer",
    output_empty_mcp: "The server answered with nothing",
    retry_question_mcp: "The first call may have gone out: it reached the server, or may have, before it failed. Sending again may send it twice. Check by hand first",
    retry_note_mcp: "Calls the same tool with exactly the arguments shown: the server and the tool are checked again first",
};

/// Russian.
pub const OUTBOX_RU: OutboxStrings = OutboxStrings {
    title: "Исходящие",
    counter: "Исходящие: {n}",
    counter_more: "Исходящие: {n}+",
    pending_heading: "Ждут решения: {n}",
    journal_heading: "Журнал",
    loading: "Читаю «Исходящие»…",
    empty: "Ничего не ждёт отправки, и ничего ещё не уходило",
    more: "Показать ещё",
    unsupported: "Движок старше 1.21, «Исходящих» в нём нет. Обновите Navak и перезапустите движок",
    classes: [
        "git push",
        "Pull request",
        "Публикация",
        "Деплой",
        "Сообщение",
        "Неизвестное действие наружу",
        "Публикация артефакта",
        "Запуск сервера проекта",
        "Передать журнал сервера этой сессии",
    ],
    published_link: "Ссылка на файл",
    copy_link: "Копировать ссылку",
    upload_bytes: "{n} байт",
    file_preview: "Фрагмент файла",
    publish_version: "Опубликовать версию",
    class_other: "Действие «{class}»",
    recipient: "Кому / куда",
    cwd: "Выполнится в",
    text: "Что уйдёт",
    size: "{n} байт · строк: {lines}",
    translation: "Перевод (не отправляется)",
    edited: "✎ Текст изменён вами ({n})",
    sources: [
        "Ваши слова",
        "Составлено агентом",
        "Составлено агентом из файла",
        "Составлено агентом из письма",
        "Составлено агентом со страницы",
        "Источник неизвестен",
    ],
    session: "Сессия {id}",
    go_to_session: "Открыть сессию",
    states: [
        "● Ждёт решения",
        "◐ Одобрено, ещё не отправлено",
        "↑ Отправляется",
        "✓ Отправлено",
        "✗ Не удалось: отправка не прошла",
        "! Прервано, проверьте вручную, ушло ли",
        "✗ Не удалось: причина неизвестна",
        "⊘ Отклонено",
        "⌛ Истекло: ждало больше 7 дней",
        "? Неизвестное состояние",
        "! Превышено время, остановлено: проверьте вручную, ушло ли",
        "✗ Не выполнено: команда уже не та, что одобрена",
        "✗ Не выполнено: папки больше нет",
        "✗ Не выполнено: неизвестна оболочка команды",
        "✗ Не выполнено: оболочка не установлена",
        "✗ Не выполнено: Navak пока не умеет отправлять такое",
        "! Выполнено, но удалённая ветка не совпадает: проверьте вручную",
        "✗ Не отправлено: инструмент изменился или пропал",
        "✗ Не отправлено: сервер недоступен",
        "! Ушло без ответа: проверьте вручную, дошло ли",
        "✗ Не выполнено: push не прошёл проверку цели",
        "✗ Не выполнено: запрещено вашим правилом",
    ],
    send: "Отправить",
    send_repeat: "Отправить ещё раз (дважды не уйдёт)",
    confirm: "Нажмите «Отправить» ещё раз, чтобы отправить ровно то, что показано",
    deciding: "Решение ушло движку…",
    edit: "Править",
    save: "Сохранить",
    saving: "Сохраняю…",
    cancel: "Отмена",
    edit_note: "После сохранения «Отправить» снова нужно нажать дважды; перевод сбросится",
    reject: "Отклонить",
    log: "Журнал записи",
    log_loading: "Читаю журнал…",
    steps: [
        "создано",
        "одобрено",
        "отклонено",
        "истекло",
        "текст изменён",
        "отправляется",
        "отправлено",
        "не удалось",
        "другой шаг",
        "отправлено снова (повтор)",
        "отложено",
    ],
    actors: ["вы", "движок", "кто-то другой", "вы через Telegram"],
    ago: "{age} назад",
    err_unsupported: "Движок старше 1.21, «Исходящих» в нём нет. Обновите Navak и перезапустите движок",
    err_gone: "Этой записи больше нет",
    err_conflict: "Запись уже решена, истекла или изменилась. Карточка показывает её как есть",
    err_changed: "Текст изменился, проверьте заново. Ничего не отправлено",
    err_bad_request: "Движок не принял запрос",
    err_too_large: "Текст больше 256 КБ",
    err_empty: "Текст не может быть пустым",
    err_unsure: "Ответ не пришёл: решение могло пройти. Повторное нажатие дважды ничего не отправит",
    err_failed: "Не получилось: {reason}",
    keys: "↑↓ выбрать · Esc закрыть",
    list_label: "Записи «Исходящих»",
    outcome_heading: "Итог",
    approved_note: "Одобрено: движок вот-вот выполнит",
    sending_note: "Выполняется одобренная команда…",
    checks: [
        "Проверено: сверено с удалённой веткой, в ней ровно то, что отправлено",
        "В удалённой ветке не то, что отправлено",
        "Проверен только код возврата",
        "Не проверялось",
        "Проверено способом, который эта версия Navak не знает",
        "Сервер ответил id отправленного: по нему можно убедиться, что ушло один раз",
        "Сервер ответил без id отправленного: проверен только его ответ",
        "Сервер WebDAV принял эту версию",
    ],
    advice: [
        "Движок остановился, пока команда выполнялась. Проверьте вручную, ушло ли (для push — удалённую ветку). Сам Navak повторно не отправит",
        "Посмотрите вывод ниже. Если отправить всё же нужно, попросите агента выполнить команду снова: она придёт сюда новой записью",
        "Команда шла слишком долго и остановлена. Проверьте вручную, ушло ли, прежде чем просить агента снова",
        "Ничего не запускалось. Текст больше не читается как одобренное действие: попросите агента заново о нужной команде",
        "Ничего не запускалось. Папки, в которой выполняется команда, больше нет: верните её или попросите агента выполнить из другой папки",
        "Ничего не запускалось. Navak не знает, для какой оболочки написана команда: попросите агента выполнить её снова",
        "Ничего не запускалось. Оболочка команды не установлена: установите её или попросите агента о команде для другой оболочки",
        "Ничего не запускалось. Navak пока не умеет отправлять такое действие: если нужно, отправьте вручную",
        "Команда сообщила об успехе, но в удалённой ветке не то, что отправлено. Проверьте вручную, что там",
        "Не ушло по причине, которую эта версия Navak не знает. Проверьте вручную, ушло ли; обновление Navak может объяснить подробнее",
        "Ничего не отправлено. Сервер под этим именем теперь настроен иначе (другая программа, аргументы или адрес), или инструмента больше нет, или он принимает другие аргументы, чем при удержании: проверьте сервер, затем отправьте снова или попросите агента заново",
        "Ничего не отправлено. Сервер не запустился, недоступен или не принял вызов: проверьте его в панели MCP, затем отправьте снова",
        "Вызов ушёл на сервер, но ответа нет: могло уйти. Прежде чем отправлять снова, проверьте, куда оно идёт (почту, чат)",
        "Сервер ответил ошибкой, его ответ ниже. Часть работы он мог сделать: проверьте, прежде чем отправлять снова",
        "Сервер не ответил вовремя, вызов прерван: могло уйти. Прежде чем отправлять снова, проверьте, куда оно идёт",
        "Ничего не запускалось. Navak не отправил это, причина написана ниже. Если изменилась цель push или файл, который команда отправляет, карточка показывает их как сейчас: посмотрите и повторите, если отправить нужно",
        "Ничего не запускалось. Это действие запрещает ваше правило, оно названо ниже. Если отправить нужно, сначала измените правило",
    ],
    nothing_ran: "Ничего не запускалось",
    exit_code: "Код возврата {code}",
    stopped: "Остановлено, не завершившись",
    took: "Заняло {s} с",
    decimal: ",",
    output_show: "Показать вывод",
    output_hide: "Скрыть вывод",
    output_label: "Вывод команды",
    output_cut: "Сохранён только конец вывода",
    output_empty: "Команда ничего не вывела",
    retry: "Отправить снова",
    retry_repeat: "Отправить снова (дважды не запустится)",
    retry_note: "Выполнится ровно показанный текст тем же путём, что в первый раз: папка, оболочка и вид действия проверяются заново",
    retrying: "Повтор ушёл движку…",
    retry_question: "Первая попытка могла уйти: команда выполнялась или могла выполниться, прежде чем не удалась. Повтор может отправить её дважды. Сначала проверьте вручную",
    retry_push_check: "Перед повтором push движок сверит удалённую ветку: если в ней уже то, что ушло бы, push не запустится",
    retry_confirm: "Понимаю, что могло уйти: отправить снова",
    err_retry_unsure: "Ответ не пришёл: повтор мог пройти. Повторное нажатие дважды ничего не запустит",
    err_retry_conflict: "Запись уже не в состоянии «не удалось»: её повторили в другом окне или она изменилась. Сейчас ничего не запущено. Карточка показывает её как есть",
    err_already_retried: "Движок уже принял этот повтор: второй раз ничего не запущено",
    err_confirmation: "Движок просит подтвердить, что первая попытка могла уйти. Ничего не изменилось",
    err_retry_unsupported: "Движок старше 1.28 и не умеет отправлять неудавшуюся запись снова. Обновите Navak и перезапустите движок",
    mcp_kinds: [
        "Письмо",
        "Сообщение",
        "Публикация",
        "Незнакомый инструмент",
        "Вызов инструмента",
    ],
    mcp_call: "Сервер «{server}» · инструмент «{words}» ({tool})",
    mcp_roles: [
        "Кому",
        "Копия",
        "Скрытая копия",
        "Тема",
        "Канал",
        "Текст",
        "Вложения",
    ],
    mcp_hidden: "Скрыто: секрет. Уйдёт как был, здесь его не изменить",
    mcp_unknown_tool: "Navak не знает этот инструмент — проверьте, что он делает, прежде чем отправлять",
    mcp_args_raw: "Аргументы не JSON-объект, показаны как пришли",
    mcp_no_args: "У вызова нет аргументов",
    send_mail: "Отправить письмо {to}",
    send_mail_bare: "Отправить письмо",
    send_message: "Отправить сообщение {to}",
    send_message_bare: "Отправить сообщение",
    send_post: "Опубликовать через «{tool}»",
    send_call: "Вызвать «{tool}» на «{server}»",
    edit_json: "Править как JSON",
    edit_note_mcp: "Текстовые поля правятся на месте, скрытые значения остаются как есть. После сохранения «Отправить» снова нужно нажать дважды",
    err_mcp_not_json: "Это не JSON: чтение остановилось на строке {line}, позиции {column}. Ничего не отправлено",
    err_hidden_edit: "Скрытые данные здесь изменить нельзя. Сохранить можно только видимые поля.",
    err_mcp_not_object: "Аргументы должны быть одним JSON-объектом в фигурных скобках. Ничего не отправлено",
    err_mcp_masked: "Скрытое значение «{key}» изменено или перенесено. Секрет здесь не изменить: оставьте его как показан или замените значение целиком. Ничего не отправлено",
    err_mcp_not_editable: "«{key}» на месте не правится: используйте «Править как JSON». Ничего не отправлено",
    err_mcp_refused: "Движок не принял аргументы: изменено скрытое значение или это не один JSON-объект. Запись осталась как была",
    sent_id: "Отправлено, id: {id}",
    copy_sent_id: "Копировать id",
    answered: "Сервер ответил",
    no_answer: "Ушло, ответа нет",
    output_label_mcp: "Ответ сервера",
    output_empty_mcp: "Сервер ответил пустым ответом",
    retry_question_mcp: "Первый вызов мог уйти: он дошёл или мог дойти до сервера, прежде чем не удался. Повтор может отправить его дважды. Сначала проверьте вручную",
    retry_note_mcp: "Тот же инструмент вызовется ровно с показанными аргументами: сервер и инструмент сначала проверяются заново",
};
