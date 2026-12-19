//! Strings of the tool rules panel, in both languages. They reach the views
//! through [`crate::i18n::Strings::rules`].

/// Strings of the tool rules panel.
#[derive(Debug)]
pub struct RulesStrings {
    /// `ru` or `en`: the language `rules.test` explains in.
    pub lang: &'static str,
    /// The panel's title and name for screen readers.
    pub title: &'static str,
    /// The list's name for screen readers.
    pub list_label: &'static str,
    /// A new rule.
    pub new_rule: &'static str,
    /// Reading.
    pub loading: &'static str,
    /// The engine is older than 1.27.
    pub unsupported: &'static str,
    /// No rules of the owner's.
    pub empty_title: &'static str,
    /// What rules are for, under the empty list.
    pub empty_body: &'static str,
    /// The owner's file is broken; `{why}`, `{path}`.
    pub file_broken: &'static str,
    /// The engine refused to change the broken file; `{path}`.
    pub file_locked: &'static str,
    /// The settings folder when its path is unknown.
    pub file_somewhere: &'static str,
    /// A call failed; `{reason}`.
    pub failed: &'static str,
    /// The engine refused a delete; `{why}`.
    pub refused: &'static str,
    /// Saved; `{ids}`.
    pub saved: &'static str,
    /// Deleted; `{id}`.
    pub deleted: &'static str,
    /// Deleted elsewhere.
    pub gone: &'static str,
    /// Allow.
    pub action_allow: &'static str,
    /// Ask.
    pub action_ask: &'static str,
    /// Deny.
    pub action_deny: &'static str,
    /// A rule that does not act.
    pub action_broken: &'static str,
    /// Built in.
    pub origin_builtin: &'static str,
    /// The owner's.
    pub origin_owner: &'static str,
    /// Remembered from a request card.
    pub origin_remembered: &'static str,
    /// Everywhere.
    pub scope_all: &'static str,
    /// Calls of one agent; `{agent}`.
    pub scope_agent: &'static str,
    /// One project; `{path}`.
    pub scope_project: &'static str,
    /// One session; `{id}`.
    pub scope_session: &'static str,
    /// A scope the window does not know; `{scope}`.
    pub scope_other: &'static str,
    /// A built-in rule, whose text the engine does not send; `{id}`.
    pub catches_builtin: &'static str,
    /// Every call of a tool; `{tool}`.
    pub catches_tool: &'static str,
    /// Commands of a tool starting with words; `{tool}`, `{pattern}`.
    pub catches_command: &'static str,
    /// Exactly one command; `{tool}`, `{pattern}`.
    pub catches_command_exact: &'static str,
    /// Paths of a tool; `{tool}`, `{pattern}`.
    pub catches_path: &'static str,
    /// Calls with certain arguments; `{tool}`.
    pub catches_args: &'static str,
    /// An MCP tool; `{target}`.
    pub catches_mcp: &'static str,
    /// A class of commands; `{class}`.
    pub catches_class: &'static str,
    /// A rule whose text could not be read.
    pub catches_unknown: &'static str,
    /// Why a rule does not act; `{why}`.
    pub problem: &'static str,
    /// The rule's note; `{note}`.
    pub note: &'static str,
    /// Until when the rule acts; `{time}`.
    pub expires: &'static str,
    /// Built-in rules are not changed.
    pub builtin_note: &'static str,
    /// Change.
    pub edit: &'static str,
    /// Delete.
    pub delete: &'static str,
    /// Delete, second press.
    pub delete_confirm: &'static str,
    /// The line over an armed delete.
    pub delete_armed: &'static str,
    /// The card of a new rule.
    pub form_new: &'static str,
    /// The card of an existing rule; `{id}`.
    pub form_edit: &'static str,
    /// The rule could not be read whole.
    pub form_partial: &'static str,
    /// Label: id.
    pub f_id: &'static str,
    /// The id is not changed from the card.
    pub f_id_locked: &'static str,
    /// Label: action.
    pub f_action: &'static str,
    /// Label: what it is about.
    pub f_target: &'static str,
    /// Target kind: tool.
    pub target_tool: &'static str,
    /// Target kind: MCP tool.
    pub target_mcp: &'static str,
    /// Target kind: class.
    pub target_class: &'static str,
    /// Hint of a tool target.
    pub target_tool_hint: &'static str,
    /// Hint of an MCP target.
    pub target_mcp_hint: &'static str,
    /// Hint of a class target.
    pub target_class_hint: &'static str,
    /// Label: pattern.
    pub f_pattern: &'static str,
    /// Pattern kind: none.
    pub pattern_none: &'static str,
    /// Pattern kind: command.
    pub pattern_command: &'static str,
    /// Pattern kind: path.
    pub pattern_path: &'static str,
    /// Pattern kind: arguments kept from the file.
    pub pattern_args: &'static str,
    /// The whole command must match.
    pub exact_on: &'static str,
    /// The command's first words must match.
    pub exact_off: &'static str,
    /// Label: scope.
    pub f_scope: &'static str,
    /// Label: the folder of a project scope.
    pub f_scope_project: &'static str,
    /// Label: the id of a session scope.
    pub f_scope_session: &'static str,
    /// Label: note.
    pub f_note: &'static str,
    /// Optional.
    pub f_optional: &'static str,
    /// Label: must match.
    pub f_match: &'static str,
    /// Label: must not match.
    pub f_not_match: &'static str,
    /// How examples are written.
    pub examples_hint: &'static str,
    /// Fields kept from the file.
    pub kept_note: &'static str,
    /// Save.
    pub save: &'static str,
    /// Saving.
    pub saving: &'static str,
    /// Leave the card.
    pub cancel: &'static str,
    /// Required.
    pub p_empty: &'static str,
    /// The id's characters.
    pub p_bad_id: &'static str,
    /// Too long; `{max}`.
    pub p_too_long: &'static str,
    /// `server/tool`.
    pub p_server_tool: &'static str,
    /// An example line is not valid; `{line}`.
    pub p_bad_example: &'static str,
    /// The engine's words; `{why}`.
    pub p_engine: &'static str,
    /// The check's title.
    pub test_title: &'static str,
    /// What the check is for.
    pub test_hint: &'static str,
    /// Label: agent.
    pub t_agent: &'static str,
    /// Label: tool.
    pub t_tool: &'static str,
    /// Label: the command, path or input.
    pub t_text: &'static str,
    /// Placeholder of the command field.
    pub t_text_hint: &'static str,
    /// Label: project folder.
    pub t_project: &'static str,
    /// Check.
    pub t_run: &'static str,
    /// Asking.
    pub t_asking: &'static str,
    /// No tool.
    pub t_no_tool: &'static str,
    /// No command or path.
    pub t_no_text: &'static str,
    /// Not a JSON object.
    pub t_bad_json: &'static str,
    /// The check failed; `{reason}`.
    pub t_failed: &'static str,
    /// Would run.
    pub outcome_allow: &'static str,
    /// Would ask every time.
    pub outcome_ask: &'static str,
    /// Would be shown as the agent asks.
    pub outcome_show: &'static str,
    /// Would wait in the Outbox.
    pub outcome_outbox: &'static str,
    /// Would be refused.
    pub outcome_deny: &'static str,
    /// An outcome this build does not know.
    pub outcome_other: &'static str,
    /// The rule that decided; `{id}`.
    pub decided_by: &'static str,
    /// No rule decided.
    pub decided_by_none: &'static str,
    /// The class of the command; `{class}`.
    pub class: &'static str,
    /// Claude Code.
    pub agent_claude: &'static str,
    /// Codex.
    pub agent_codex: &'static str,
    /// The keys of the list.
    pub keys: &'static str,
    /// The keys of the card.
    pub form_keys: &'static str,
}

/// English.
pub const RULES_EN: RulesStrings = RulesStrings {
    lang: "en",
    title: "Tool rules",
    list_label: "Rules",
    new_rule: "New rule",
    loading: "Reading the rules…",
    unsupported: "This engine is older than Navak 1.27 and keeps no tool rules. Update Navak to use them.",
    empty_title: "No rules of your own yet",
    empty_body: "A rule allows, asks or refuses a tool call of Claude Code or Codex before you see it. The built-in rules above always apply.",
    file_broken: "The rule file cannot be read: {why}. None of your rules act, and Navak will not change the file until you fix it by hand: {path}",
    file_locked: "Navak did not change the rule file: it cannot be read and must be fixed by hand first: {path}",
    file_somewhere: "tool-rules.toml in the Navak settings folder",
    failed: "The rules could not be read or changed: {reason}",
    refused: "The engine refused: {why}",
    saved: "Saved: {ids}",
    deleted: "Deleted: {id}",
    gone: "That rule was already deleted elsewhere.",
    action_allow: "Allow",
    action_ask: "Ask",
    action_deny: "Deny",
    action_broken: "Does not act",
    origin_builtin: "built-in",
    origin_owner: "yours",
    origin_remembered: "remembered",
    scope_all: "everywhere",
    scope_agent: "{agent} only",
    scope_project: "in project {path}",
    scope_session: "in session {id}",
    scope_other: "where: {scope}",
    catches_builtin: "Built-in rule {id}",
    catches_tool: "every call of {tool}",
    catches_command: "{tool} commands starting with “{pattern}”",
    catches_command_exact: "the {tool} command “{pattern}” exactly",
    catches_path: "{tool} on paths like “{pattern}”",
    catches_args: "{tool} calls with certain arguments",
    catches_mcp: "MCP tool {target}",
    catches_class: "commands of class “{class}”",
    catches_unknown: "a rule that could not be read",
    problem: "Does not act: {why}",
    note: "Note: {note}",
    expires: "Acts until {time}",
    builtin_note: "Built-in rules come with Navak and cannot be changed. A rule of yours can only make them stricter.",
    edit: "Change",
    delete: "Delete",
    delete_confirm: "Delete for good",
    delete_armed: "Press Delete again to delete this rule.",
    form_new: "New rule",
    form_edit: "Rule {id}",
    form_partial: "This rule could not be read whole. Fill in what is missing; the engine checks it all on save.",
    f_id: "Id (a-z, 0-9, - and _)",
    f_id_locked: "The id of a saved rule is not changed here.",
    f_action: "Action",
    f_target: "Applies to",
    target_tool: "Tool",
    target_mcp: "MCP tool",
    target_class: "Class of commands",
    target_tool_hint: "Bash, PowerShell, Write, WebFetch…",
    target_mcp_hint: "server/tool, * allowed: telegram/send_*",
    target_class_hint: "git_push, outward, safe…",
    f_pattern: "Pattern",
    pattern_none: "Every call",
    pattern_command: "Command",
    pattern_path: "Path",
    pattern_args: "Arguments (kept from the file)",
    exact_on: "Whole command",
    exact_off: "First words",
    f_scope: "Where",
    f_scope_project: "Project folder",
    f_scope_session: "Session id",
    f_note: "Note",
    f_optional: "optional",
    f_match: "Must match (one call per line)",
    f_not_match: "Must not match (one call per line)",
    examples_hint: "A line is a command, a path, or server/tool for an MCP rule; { … } is a TOML table. The engine runs every example when it saves.",
    kept_note: "Kept as in the file: {fields}",
    save: "Save",
    saving: "Saving…",
    cancel: "Cancel",
    p_empty: "Required.",
    p_bad_id: "Only a-z, 0-9, - and _, at most 64.",
    p_too_long: "At most {max} characters.",
    p_server_tool: "Write it as server/tool.",
    p_bad_example: "Line {line} is not valid TOML.",
    p_engine: "{why}",
    test_title: "Check a command",
    test_hint: "What would happen to this call now, and which rule decides it. Nothing runs.",
    t_agent: "Agent",
    t_tool: "Tool",
    t_text: "Command, path or JSON input",
    t_text_hint: "git push origin main",
    t_project: "Project folder",
    t_run: "Check",
    t_asking: "Checking…",
    t_no_tool: "Name the tool.",
    t_no_text: "Write the command or the path.",
    t_bad_json: "The input starts with { but is not a JSON object.",
    t_failed: "The engine could not check it: {reason}",
    outcome_allow: "Runs without asking",
    outcome_ask: "Asks you every time",
    outcome_show: "Asks you, as without rules",
    outcome_outbox: "Waits in the Outbox",
    outcome_deny: "Refused",
    outcome_other: "Something this version does not know",
    decided_by: "Decided by rule {id}",
    decided_by_none: "No rule decided it",
    class: "Class: {class}",
    agent_claude: "Claude Code",
    agent_codex: "Codex",
    keys: "↑↓ move · N new · E change · Delete twice deletes · Ctrl+Enter in the check runs it · Esc closes",
    form_keys: "Ctrl+Enter saves · Esc leaves",
};

/// Russian.
pub const RULES_RU: RulesStrings = RulesStrings {
    lang: "ru",
    title: "Правила инструментов",
    list_label: "Правила",
    new_rule: "Новое правило",
    loading: "Читаю правила…",
    unsupported: "Движок старше Navak 1.27 и не хранит правил по инструментам. Обновите Navak, чтобы ими пользоваться.",
    empty_title: "Своих правил пока нет",
    empty_body: "Правило разрешает, спрашивает или запрещает вызов инструмента Claude Code или Codex до того, как вы его увидите. Встроенные правила выше действуют всегда.",
    file_broken: "Файл правил не читается: {why}. Ни одно ваше правило не действует, и Navak не изменит файл, пока его не поправят руками: {path}",
    file_locked: "Navak не изменил файл правил: он не читается, сначала поправьте его руками: {path}",
    file_somewhere: "tool-rules.toml в папке настроек Navak",
    failed: "Не удалось прочитать или изменить правила: {reason}",
    refused: "Движок отказал: {why}",
    saved: "Сохранено: {ids}",
    deleted: "Удалено: {id}",
    gone: "Это правило уже удалили в другом месте.",
    action_allow: "Разрешить",
    action_ask: "Спросить",
    action_deny: "Запретить",
    action_broken: "Не действует",
    origin_builtin: "встроенное",
    origin_owner: "ваше",
    origin_remembered: "запомнено",
    scope_all: "везде",
    scope_agent: "только {agent}",
    scope_project: "в проекте {path}",
    scope_session: "в сессии {id}",
    scope_other: "где: {scope}",
    catches_builtin: "Встроенное правило {id}",
    catches_tool: "любой вызов {tool}",
    catches_command: "команды {tool}, начинающиеся с «{pattern}»",
    catches_command_exact: "ровно команда {tool} «{pattern}»",
    catches_path: "{tool} для путей вида «{pattern}»",
    catches_args: "вызовы {tool} с заданными аргументами",
    catches_mcp: "инструмент MCP {target}",
    catches_class: "команды класса «{class}»",
    catches_unknown: "правило, которое не читается",
    problem: "Не действует: {why}",
    note: "Заметка: {note}",
    expires: "Действует до {time}",
    builtin_note: "Встроенные правила приходят со Navak и не меняются. Ваше правило может сделать их только строже.",
    edit: "Изменить",
    delete: "Удалить",
    delete_confirm: "Удалить насовсем",
    delete_armed: "Нажмите Delete ещё раз, чтобы удалить правило.",
    form_new: "Новое правило",
    form_edit: "Правило {id}",
    form_partial: "Правило не прочиталось целиком. Заполните, чего не хватает; при сохранении движок проверит всё.",
    f_id: "Имя (a-z, 0-9, - и _)",
    f_id_locked: "Имя сохранённого правила здесь не меняется.",
    f_action: "Действие",
    f_target: "К чему",
    target_tool: "Инструмент",
    target_mcp: "Инструмент MCP",
    target_class: "Класс команд",
    target_tool_hint: "Bash, PowerShell, Write, WebFetch…",
    target_mcp_hint: "сервер/инструмент, можно *: telegram/send_*",
    target_class_hint: "git_push, outward, safe…",
    f_pattern: "Шаблон",
    pattern_none: "Любой вызов",
    pattern_command: "Команда",
    pattern_path: "Путь",
    pattern_args: "Аргументы (как в файле)",
    exact_on: "Вся команда",
    exact_off: "Первые слова",
    f_scope: "Где",
    f_scope_project: "Папка проекта",
    f_scope_session: "Номер сессии",
    f_note: "Заметка",
    f_optional: "необязательно",
    f_match: "Должно совпасть (по вызову в строке)",
    f_not_match: "Не должно совпасть (по вызову в строке)",
    examples_hint: "Строка — команда, путь или сервер/инструмент для правила MCP; { … } — таблица TOML. При сохранении движок прогоняет каждый пример.",
    kept_note: "Сохраняется как в файле: {fields}",
    save: "Сохранить",
    saving: "Сохраняю…",
    cancel: "Отмена",
    p_empty: "Нужно заполнить.",
    p_bad_id: "Только a-z, 0-9, - и _, не длиннее 64.",
    p_too_long: "Не длиннее {max} знаков.",
    p_server_tool: "Пишется как сервер/инструмент.",
    p_bad_example: "Строка {line} — неверный TOML.",
    p_engine: "{why}",
    test_title: "Проверить команду",
    test_hint: "Что будет с этим вызовом сейчас и какое правило это решит. Ничего не запускается.",
    t_agent: "Агент",
    t_tool: "Инструмент",
    t_text: "Команда, путь или ввод в JSON",
    t_text_hint: "git push origin main",
    t_project: "Папка проекта",
    t_run: "Проверить",
    t_asking: "Проверяю…",
    t_no_tool: "Укажите инструмент.",
    t_no_text: "Напишите команду или путь.",
    t_bad_json: "Ввод начинается с {, но это не объект JSON.",
    t_failed: "Движок не смог проверить: {reason}",
    outcome_allow: "Выполнится без вопроса",
    outcome_ask: "Спросит каждый раз",
    outcome_show: "Спросит, как без правил",
    outcome_outbox: "Уйдёт в «Исходящие» ждать подтверждения",
    outcome_deny: "Будет отклонено",
    outcome_other: "Что-то, чего эта версия не знает",
    decided_by: "Решило правило {id}",
    decided_by_none: "Ни одно правило не решало",
    class: "Класс: {class}",
    agent_claude: "Claude Code",
    agent_codex: "Codex",
    keys: "↑↓ — выбор · N — новое · E — изменить · Delete дважды — удалить · Ctrl+Enter в проверке — проверить · Esc — закрыть",
    form_keys: "Ctrl+Enter — сохранить · Esc — выйти",
};
