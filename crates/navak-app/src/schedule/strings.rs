//! Strings of the scheduled tasks panel, in both languages. They reach the
//! views through [`crate::i18n::Strings::schedule`].

use navak_schedule::Lang;

/// Notes of a Claude Desktop task with words, in the order of
/// [`ScheduleStrings::notes`].
pub const NOTES: [&str; 13] = [
    "no_header",
    "unclosed_header",
    "broken_header_lines",
    "name_from_folder",
    "empty_prompt",
    "lossy_text",
    "undocumented_source",
    "schedule_not_found",
    "schedule_unreadable",
    "schedule_invalid",
    "schedule_ambiguous",
    "cwd_not_found",
    "enabled_unknown",
];

/// Why a folder of Claude Desktop's tasks was not read, in the order of
/// [`ScheduleStrings::skips`].
pub const SKIPS: [&str; 6] = [
    "link",
    "no_task_file",
    "too_large",
    "not_text",
    "bad_name",
    "unreadable",
];

/// Strings of the scheduled tasks.
#[derive(Debug)]
pub struct ScheduleStrings {
    /// The language schedules are put in words in.
    pub lang: Lang,
    /// The panel's title and name for screen readers.
    pub title: &'static str,
    /// The list's name for screen readers.
    pub list_label: &'static str,
    /// The list is being read.
    pub loading: &'static str,
    /// No tasks: what this is.
    pub empty_title: &'static str,
    /// No tasks: how to start.
    pub empty_body: &'static str,
    /// The engine has no scheduled tasks.
    pub unsupported: &'static str,
    /// `[schedule] enabled = false`.
    pub scheduler_off: &'static str,
    /// Button: a new task.
    pub new_task: &'static str,
    /// Button: change the task.
    pub edit: &'static str,
    /// Button: switch on.
    pub enable: &'static str,
    /// Button: switch off.
    pub disable: &'static str,
    /// Button: start now.
    pub run_now: &'static str,
    /// Button: delete.
    pub delete: &'static str,
    /// Button: delete, after the first press.
    pub delete_confirm: &'static str,
    /// What the second press does.
    pub delete_armed: &'static str,
    /// Button: move Claude Desktop's tasks in.
    pub import: &'static str,
    /// Button: more runs.
    pub more_runs: &'static str,
    /// Button: open the run's session.
    pub go_to_session: &'static str,
    /// Button: back to the list.
    pub back: &'static str,
    /// Keys of the list.
    pub keys: &'static str,
    /// Keys of the card.
    pub keys_form: &'static str,
    /// Keys of the preview.
    pub keys_import: &'static str,
    /// A switched-on task.
    pub on: &'static str,
    /// A switched-off task.
    pub off: &'static str,
    /// A run is going.
    pub running: &'static str,
    /// No schedule: by hand only.
    pub no_schedule: &'static str,
    /// The next start: `{time}`.
    pub next_run: &'static str,
    /// No next start.
    pub no_next: &'static str,
    /// Never ran.
    pub never_ran: &'static str,
    /// The stored schedule cannot be used: `{why}`.
    pub task_problem: &'static str,
    /// Today at `{time}`.
    pub today: &'static str,
    /// Tomorrow at `{time}`.
    pub tomorrow: &'static str,
    /// Yesterday at `{time}`.
    pub yesterday: &'static str,
    /// Label: the prompt.
    pub prompt: &'static str,
    /// Label: the schedule.
    pub schedule: &'static str,
    /// Label: the folder.
    pub folder: &'static str,
    /// No folder.
    pub no_folder: &'static str,
    /// Label: agent and model.
    pub agent: &'static str,
    /// The agent's own choice of model.
    pub model_default: &'static str,
    /// Label: the budget.
    pub budget: &'static str,
    /// No budget.
    pub budget_none: &'static str,
    /// `{n}` minutes at most.
    pub budget_minutes: &'static str,
    /// `{n}` turns at most.
    pub budget_turns: &'static str,
    /// The task's permission mode.
    pub mode_note: &'static str,
    /// A stored mode the card drops on save: `{mode}`.
    pub dropped_mode: &'static str,
    /// A task that came from Claude Desktop and is still off.
    pub imported_off: &'static str,
    /// Heading of the history.
    pub history: &'static str,
    /// The history is being read.
    pub history_loading: &'static str,
    /// No runs yet.
    pub history_empty: &'static str,
    /// Several start times in one record: `{n}`, `{first}`, `{last}`.
    pub run_slots: &'static str,
    /// Statuses of a run: running, done, failed, skipped, overlapped,
    /// interrupted, a status of a later engine.
    pub statuses: [&'static str; 7],
    /// Reasons of a run, in the order of [`super::words::REASONS`], then a
    /// reason of a later engine.
    pub reasons: [&'static str; 17],
    /// Title of the card of a new task.
    pub form_new: &'static str,
    /// Title of the card of a stored task.
    pub form_edit: &'static str,
    /// Label: the name.
    pub f_name: &'static str,
    /// Label: the prompt.
    pub f_prompt: &'static str,
    /// Label: the schedule.
    pub f_cron: &'static str,
    /// Placeholder and help of the schedule.
    pub f_cron_hint: &'static str,
    /// Label: the folder.
    pub f_cwd: &'static str,
    /// Before the known projects.
    pub f_projects: &'static str,
    /// Label: the agent.
    pub f_agent: &'static str,
    /// Label: the model.
    pub f_model: &'static str,
    /// Opens the list of models offered by the selected account.
    pub f_models: &'static str,
    /// Label: minutes at most.
    pub f_minutes: &'static str,
    /// Label: turns at most.
    pub f_turns: &'static str,
    /// Placeholder of an optional field.
    pub f_optional: &'static str,
    /// Switch: starts on its own.
    pub f_enabled: &'static str,
    /// The schedule field is empty.
    pub cron_empty: &'static str,
    /// The next start of the typed schedule: `{time}`.
    pub cron_next: &'static str,
    /// The typed schedule never starts again.
    pub cron_never: &'static str,
    /// The zone the schedule is read in: `{zone}`.
    pub zone: &'static str,
    /// Button: save.
    pub save: &'static str,
    /// Saving.
    pub saving: &'static str,
    /// Button: cancel.
    pub cancel: &'static str,
    /// Some fields need fixing.
    pub form_problems: &'static str,
    /// Required.
    pub p_empty: &'static str,
    /// Longer than `{n}`.
    pub p_too_long: &'static str,
    /// Five fields needed, `{n}` given.
    pub p_cron_fields: &'static str,
    /// A cron field is wrong: `{why}`.
    pub p_cron_invalid: &'static str,
    /// Unknown time zone `{zone}`.
    pub p_time_zone: &'static str,
    /// Not a full path.
    pub p_not_absolute: &'static str,
    /// Not a whole number.
    pub p_not_number: &'static str,
    /// From `{min}` to `{max}`.
    pub p_out_of_range: &'static str,
    /// Needed to start on its own.
    pub p_needed: &'static str,
    /// The engine's limit: `{why}`.
    pub p_limit: &'static str,
    /// The engine is older than 1.24.
    pub err_unsupported: &'static str,
    /// The task is gone.
    pub err_gone: &'static str,
    /// A run is going.
    pub err_busy: &'static str,
    /// Too many tasks.
    pub err_limit: &'static str,
    /// The engine refused: `{why}`.
    pub err_refused: &'static str,
    /// The call failed: `{reason}`.
    pub err_failed: &'static str,
    /// No answer came.
    pub err_unsure: &'static str,
    /// Saved.
    pub saved: &'static str,
    /// Deleted.
    pub deleted: &'static str,
    /// A run started.
    pub started: &'static str,
    /// `{n}` tasks came in, switched off.
    pub imported: &'static str,
    /// `{n}` were moved before.
    pub imported_already: &'static str,
    /// `{n}` were not moved.
    pub imported_refused: &'static str,
    /// Title of the preview.
    pub import_title: &'static str,
    /// The preview is being read.
    pub import_loading: &'static str,
    /// Claude Desktop has no tasks.
    pub import_empty: &'static str,
    /// Where schedules came from: not found, Claude Desktop's undocumented
    /// files, a source of a later engine.
    pub import_sources: [&'static str; 3],
    /// Schedules are read in `{zone}`.
    pub import_zone: &'static str,
    /// Tasks come in switched off.
    pub import_off: &'static str,
    /// Button: move the picked tasks: `{n}`.
    pub import_confirm: &'static str,
    /// Moving.
    pub importing: &'static str,
    /// Nothing is picked.
    pub import_nothing: &'static str,
    /// Mark of a picked candidate.
    pub picked: &'static str,
    /// Mark of a candidate not picked.
    pub unpicked: &'static str,
    /// Moved before.
    pub already_imported: &'static str,
    /// Something must be set by hand.
    pub needs_setup: &'static str,
    /// It was on in Claude Desktop.
    pub was_enabled: &'static str,
    /// Notes in the order of [`NOTES`].
    pub notes: [&'static str; 13],
    /// A note this build has no words for: `{note}`.
    pub note_other: &'static str,
    /// Folders not read: `{n}`.
    pub skipped: &'static str,
    /// Reasons in the order of [`SKIPS`].
    pub skips: [&'static str; 6],
    /// A reason this build has no words for: `{reason}`.
    pub skip_other: &'static str,
    /// Folders not looked at: `{n}`.
    pub over_limit: &'static str,
}

/// English.
pub const SCHEDULE_EN: ScheduleStrings = ScheduleStrings {
    lang: Lang::En,
    title: "Scheduled tasks",
    list_label: "Scheduled tasks",
    loading: "Reading the tasks…",
    empty_title: "No scheduled tasks yet",
    empty_body: "A scheduled task sends a prompt to a new agent session at set times, such as every weekday at 09:00. Create one with N, or move your tasks from Claude Desktop with I",
    unsupported: "This engine has no scheduled tasks: they come with protocol 1.24. Update Navak",
    scheduler_off: "The scheduler is off in the settings ([schedule] enabled = false): tasks are kept and start only by hand (R)",
    new_task: "New task",
    edit: "Edit",
    enable: "Switch on",
    disable: "Switch off",
    run_now: "Run now",
    delete: "Delete",
    delete_confirm: "Delete for good",
    delete_armed: "Press Delete again to delete the task and its history",
    import: "From Claude Desktop",
    more_runs: "Earlier runs",
    go_to_session: "Open the session",
    back: "Back",
    keys: "↑↓ tasks · N new · E edit · T on/off · R run now · Delete twice deletes · Shift+↑↓ runs · G session · PgDn earlier runs · I from Claude Desktop · Esc close",
    keys_form: "Ctrl+Enter save · Esc cancel",
    keys_import: "↑↓ move · Space pick · A all · Ctrl+Enter move in · Esc back",
    on: "● On",
    off: "○ Off",
    running: "▶ Running",
    no_schedule: "No schedule: by hand only",
    next_run: "next {time}",
    no_next: "no next start",
    never_ran: "never ran",
    task_problem: "⚠ The schedule cannot be used: {why}",
    today: "today {time}",
    tomorrow: "tomorrow {time}",
    yesterday: "yesterday {time}",
    prompt: "Prompt",
    schedule: "Schedule",
    folder: "Folder",
    no_folder: "No folder: set one to switch the task on",
    agent: "Provider",
    model_default: "the agent's default model",
    budget: "Budget",
    budget_none: "none",
    budget_minutes: "{n} min",
    budget_turns: "{n} turns",
    mode_note: "Runs in the agent's usual mode: it asks before acting, and actions that go out wait in the Outbox",
    dropped_mode: "The stored permission mode «{mode}» becomes the usual mode, with questions, when you save here",
    imported_off: "Moved from Claude Desktop switched off: check the schedule and the folder, then switch it on (T)",
    history: "Runs",
    history_loading: "Reading the runs…",
    history_empty: "No runs yet",
    run_slots: "{n} start times, {first} – {last}",
    statuses: [
        "▶ Running",
        "✓ Done",
        "✗ Failed",
        "– Skipped",
        "⇉ Overlapped",
        "■ Stopped",
        "? Unknown status",
    ],
    reasons: [
        "on time",
        "caught up after a pause",
        "started by hand",
        "missed while Navak was off",
        "older than the catch-up window",
        "a later start time ran instead",
        "the previous run was still going",
        "could not start",
        "ran out of time",
        "ran out of turns",
        "the engine stopped",
        "interrupted by you",
        "its session was deleted",
        "the agent's turn failed",
        "used more of the limit than allowed",
        "the selected provider was unavailable",
        "a reason of a newer engine",
    ],
    form_new: "New scheduled task",
    form_edit: "Edit the task",
    f_name: "Name",
    f_prompt: "Prompt",
    f_cron: "Schedule (cron)",
    f_cron_hint: "minute hour day month weekday, e.g. 0 9 * * 1-5",
    f_cwd: "Folder",
    f_projects: "Projects:",
    f_agent: "Provider",
    f_models: "Choose model",
    f_model: "Model",
    f_minutes: "Minutes at most",
    f_turns: "Turns at most",
    f_optional: "optional",
    f_enabled: "Start on schedule",
    cron_empty: "No schedule: the task starts only by hand",
    cron_next: "Next start: {time}",
    cron_never: "This schedule never starts again",
    zone: "Time zone: {zone}",
    save: "Save",
    saving: "Saving…",
    cancel: "Cancel",
    form_problems: "Fix the marked fields",
    p_empty: "Required",
    p_too_long: "Longer than {n}",
    p_cron_fields: "Needs 5 fields (minute hour day month weekday), has {n}",
    p_cron_invalid: "Not a valid schedule: {why}",
    p_time_zone: "Unknown time zone {zone}",
    p_not_absolute: "A full path, such as C:\\Projects\\site",
    p_not_number: "A whole number",
    p_out_of_range: "From {min} to {max}",
    p_needed: "Needed to start on schedule; switch «Start on schedule» off to save without it",
    p_limit: "Refused: {why}",
    err_unsupported: "This engine has no scheduled tasks (protocol 1.24)",
    err_gone: "The task is gone: deleted elsewhere",
    err_busy: "A run of the task is going: wait for it to end",
    err_limit: "As many tasks exist as Navak keeps: delete one first",
    err_refused: "The engine refused: {why}",
    err_failed: "Not done: {reason}",
    err_unsure: "No answer from the engine: look again before repeating",
    saved: "Saved",
    deleted: "Deleted",
    started: "Started: the run's session is in the history",
    imported: "Moved in: {n}, all switched off. Check each and switch it on",
    imported_already: "Moved before: {n}",
    imported_refused: "Not moved: {n}",
    import_title: "Tasks of Claude Desktop",
    import_loading: "Reading Claude Desktop's tasks…",
    import_empty: "Claude Desktop has no scheduled tasks on this computer",
    import_sources: [
        "Claude Desktop's schedules were not found: set each schedule by hand",
        "Schedules come from Claude Desktop's own files, whose format is not documented: check them",
        "Schedules come from a source this window does not know",
    ],
    import_zone: "Schedules are read in {zone}",
    import_off: "Tasks come in switched off: switch each on once checked",
    import_confirm: "Move in ({n})",
    importing: "Moving…",
    import_nothing: "Pick the tasks to move with Space",
    picked: "☑",
    unpicked: "☐",
    already_imported: "moved before",
    needs_setup: "needs setting up by hand",
    was_enabled: "was on in Claude Desktop",
    notes: [
        "no header: name and settings guessed",
        "the header is not closed",
        "some header lines were not read",
        "the name is the folder's",
        "the prompt is empty",
        "some characters were not readable",
        "read from undocumented files",
        "schedule not found",
        "schedule not readable",
        "schedule not valid here",
        "schedule found more than once",
        "folder not found",
        "unknown whether it was on",
    ],
    note_other: "note «{note}»",
    skipped: "Folders not read: {n}",
    skips: [
        "a link",
        "no task file",
        "too large",
        "not text",
        "a name Navak does not accept",
        "not readable",
    ],
    skip_other: "reason «{reason}»",
    over_limit: "Folders not looked at, too many: {n}",
};

/// Russian.
pub const SCHEDULE_RU: ScheduleStrings = ScheduleStrings {
    lang: Lang::Ru,
    title: "Задачи по расписанию",
    list_label: "Задачи по расписанию",
    loading: "Читаю задачи…",
    empty_title: "Задач по расписанию пока нет",
    empty_body: "Задача по расписанию отправляет промпт новой сессии агента в заданное время, например каждый будний день в 09:00. Создайте задачу клавишей N или перенесите свои из Claude Desktop клавишей I",
    unsupported: "У этого движка нет задач по расписанию: они появились в протоколе 1.24. Обновите Navak",
    scheduler_off: "Планировщик выключен в настройках ([schedule] enabled = false): задачи хранятся и запускаются только вручную (R)",
    new_task: "Новая задача",
    edit: "Изменить",
    enable: "Включить",
    disable: "Выключить",
    run_now: "Запустить сейчас",
    delete: "Удалить",
    delete_confirm: "Удалить насовсем",
    delete_armed: "Нажмите Delete ещё раз, чтобы удалить задачу вместе с историей",
    import: "Из Claude Desktop",
    more_runs: "Прогоны раньше",
    go_to_session: "Открыть сессию",
    back: "Назад",
    keys: "↑↓ задачи · N новая · E изменить · T вкл/выкл · R запустить · Delete дважды удаляет · Shift+↑↓ прогоны · G сессия · PgDn раньше · I из Claude Desktop · Esc закрыть",
    keys_form: "Ctrl+Enter сохранить · Esc отмена",
    keys_import: "↑↓ выбор строки · Пробел отметить · A все · Ctrl+Enter перенести · Esc назад",
    on: "● Включена",
    off: "○ Выключена",
    running: "▶ Идёт прогон",
    no_schedule: "Без расписания: только вручную",
    next_run: "следующий {time}",
    no_next: "не запланирован",
    never_ran: "ещё не запускалась",
    task_problem: "⚠ Расписание не работает: {why}",
    today: "сегодня {time}",
    tomorrow: "завтра {time}",
    yesterday: "вчера {time}",
    prompt: "Промпт",
    schedule: "Расписание",
    folder: "Папка",
    no_folder: "Папки нет: без неё задачу не включить",
    agent: "Провайдер",
    model_default: "модель агента по умолчанию",
    budget: "Бюджет",
    budget_none: "без ограничений",
    budget_minutes: "{n} мин",
    budget_turns: "{n} ходов",
    mode_note: "Работает в обычном режиме агента: спрашивает перед действиями, а действия наружу ждут в «Исходящих»",
    dropped_mode: "Сохранённый режим разрешений «{mode}» при сохранении здесь станет обычным, с вопросами",
    imported_off: "Перенесена из Claude Desktop выключенной: проверьте расписание и папку, затем включите (T)",
    history: "Прогоны",
    history_loading: "Читаю прогоны…",
    history_empty: "Прогонов ещё не было",
    run_slots: "{n} моментов, {first} – {last}",
    statuses: [
        "▶ Идёт",
        "✓ Выполнен",
        "✗ Не удался",
        "– Пропущен",
        "⇉ Перекрыт",
        "■ Прерван",
        "? Неизвестный статус",
    ],
    reasons: [
        "вовремя",
        "догнан после перерыва",
        "запущен вручную",
        "пропущен, пока Navak был выключен",
        "старше окна догона",
        "вместо него прошёл более поздний",
        "ещё шёл прошлый прогон",
        "не удалось запустить",
        "кончилось время",
        "кончились ходы",
        "движок остановился",
        "прерван вами",
        "его сессию удалили",
        "ход агента не удался",
        "съел больше разрешённой доли лимита",
        "выбранный провайдер был недоступен",
        "причина более нового движка",
    ],
    form_new: "Новая задача по расписанию",
    form_edit: "Изменить задачу",
    f_name: "Имя",
    f_prompt: "Промпт",
    f_cron: "Расписание (cron)",
    f_cron_hint: "минута час день месяц день-недели, например 0 9 * * 1-5",
    f_cwd: "Папка",
    f_projects: "Проекты:",
    f_agent: "Провайдер",
    f_models: "Выбрать модель",
    f_model: "Модель",
    f_minutes: "Минут не больше",
    f_turns: "Ходов не больше",
    f_optional: "необязательно",
    f_enabled: "Запускать по расписанию",
    cron_empty: "Без расписания задача запускается только вручную",
    cron_next: "Следующий запуск: {time}",
    cron_never: "По этому расписанию запусков больше не будет",
    zone: "Часовой пояс: {zone}",
    save: "Сохранить",
    saving: "Сохраняю…",
    cancel: "Отмена",
    form_problems: "Исправьте отмеченные поля",
    p_empty: "Нужно заполнить",
    p_too_long: "Длиннее {n}",
    p_cron_fields: "Нужно 5 полей (минута час день месяц день-недели), здесь {n}",
    p_cron_invalid: "Не расписание: {why}",
    p_time_zone: "Неизвестный часовой пояс {zone}",
    p_not_absolute: "Полный путь, например C:\\Projects\\site",
    p_not_number: "Целое число",
    p_out_of_range: "От {min} до {max}",
    p_needed: "Нужно, чтобы задача запускалась сама; снимите «Запускать по расписанию», чтобы сохранить без этого",
    p_limit: "Отказ: {why}",
    err_unsupported: "У этого движка нет задач по расписанию (протокол 1.24)",
    err_gone: "Задачи больше нет: её удалили в другом месте",
    err_busy: "Идёт прогон задачи: дождитесь конца",
    err_limit: "Задач столько, сколько Navak хранит: сначала удалите одну",
    err_refused: "Движок отказал: {why}",
    err_failed: "Не сделано: {reason}",
    err_unsure: "Движок не ответил: посмотрите заново, прежде чем повторять",
    saved: "Сохранено",
    deleted: "Удалено",
    started: "Запущено: сессия прогона — в истории",
    imported: "Перенесено: {n}, все выключены. Проверьте каждую и включите",
    imported_already: "Переносились раньше: {n}",
    imported_refused: "Не перенесено: {n}",
    import_title: "Задачи Claude Desktop",
    import_loading: "Читаю задачи Claude Desktop…",
    import_empty: "На этом компьютере у Claude Desktop нет задач по расписанию",
    import_sources: [
        "Расписания Claude Desktop не найдены: задайте расписание каждой задаче вручную",
        "Расписания взяты из собственных файлов Claude Desktop, их формат не описан: проверьте",
        "Расписания взяты из источника, которого это окно не знает",
    ],
    import_zone: "Расписания читаются в поясе {zone}",
    import_off: "Задачи переносятся выключенными: включите каждую, когда проверите",
    import_confirm: "Перенести ({n})",
    importing: "Переношу…",
    import_nothing: "Отметьте задачи для переноса пробелом",
    picked: "☑",
    unpicked: "☐",
    already_imported: "уже переносилась",
    needs_setup: "нужно донастроить вручную",
    was_enabled: "в Claude Desktop была включена",
    notes: [
        "нет заголовка: имя и настройки угаданы",
        "заголовок не закрыт",
        "часть строк заголовка не прочитана",
        "имя взято из имени папки",
        "промпт пустой",
        "часть знаков не прочиталась",
        "прочитано из неописанных файлов",
        "расписание не найдено",
        "расписание не прочитать",
        "расписание здесь не годится",
        "расписание найдено несколько раз",
        "папка не найдена",
        "неизвестно, была ли включена",
    ],
    note_other: "пометка «{note}»",
    skipped: "Папок не прочитано: {n}",
    skips: [
        "ссылка",
        "нет файла задачи",
        "слишком большая",
        "не текст",
        "имя, которое Navak не принимает",
        "не читается",
    ],
    skip_other: "причина «{reason}»",
    over_limit: "Папок не просмотрено, их слишком много: {n}",
};
