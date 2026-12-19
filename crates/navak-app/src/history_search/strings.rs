//! Strings of the history search, in both languages. They reach the views
//! through [`crate::i18n::Strings::history_search`].

/// Strings of the history search.
#[derive(Debug)]
pub struct HistorySearchStrings {
    /// The panel's title and name for screen readers.
    pub title: &'static str,
    /// The field's placeholder.
    pub placeholder: &'static str,
    /// The list's name for screen readers.
    pub list_label: &'static str,
    /// No query yet.
    pub hint: &'static str,
    /// What the query may hold.
    pub syntax: &'static str,
    /// The first answer has not come.
    pub searching: &'static str,
    /// The quiet mark while a query runs.
    pub working: &'static str,
    /// Nothing matches.
    pub empty: &'static str,
    /// Nothing matches and a filter is set.
    pub empty_filtered: &'static str,
    /// The engine has no search.
    pub unsupported: &'static str,
    /// The search is off in the settings.
    pub off: &'static str,
    /// The query failed; `{reason}`.
    pub failed: &'static str,
    /// The query went and no answer came.
    pub failed_unsure: &'static str,
    /// The index is being built; `{files}`, `{documents}`.
    pub building: &'static str,
    /// The index has not opened yet.
    pub opening: &'static str,
    /// The last pass failed; `{why}`.
    pub index_error: &'static str,
    /// Hits shown of all; `{shown}`, `{total}`.
    pub counted: &'static str,
    /// The next page is on its way.
    pub loading_more: &'static str,
    /// Filter caption: agent.
    pub f_agent: &'static str,
    /// Filter caption: project.
    pub f_project: &'static str,
    /// Filter caption: tool.
    pub f_tool: &'static str,
    /// Filter caption: period.
    pub f_period: &'static str,
    /// Any agent, project or tool.
    pub any: &'static str,
    /// Periods: all, today, 7 days, 30 days.
    pub periods: [&'static str; 4],
    /// Roles: owner, agent, tool call, tool output, other.
    pub roles: [&'static str; 5],
    /// A hit with no project.
    pub no_project: &'static str,
    /// Today at `{time}`.
    pub today: &'static str,
    /// Yesterday at `{time}`.
    pub yesterday: &'static str,
    /// Asks to confirm the rebuild.
    pub rebuild_ask: &'static str,
    /// Button: rebuild.
    pub rebuild_yes: &'static str,
    /// Button: leave as is.
    pub rebuild_no: &'static str,
    /// The rebuild started.
    pub rebuild_started: &'static str,
    /// The conversation is not a Navak session: its project opened.
    pub opened_nearest: &'static str,
    /// Neither the conversation nor its project is in the list.
    pub not_in_list: &'static str,
    /// Button: open the hit.
    pub open: &'static str,
    /// The keys under the list.
    pub keys: &'static str,
}

/// English.
pub const HISTORY_SEARCH_EN: HistorySearchStrings = HistorySearchStrings {
    title: "Search the history",
    placeholder: "Words, \"a phrase\" or prefix*",
    list_label: "Places found in past sessions",
    hint: "Finds where something was said in past sessions of Claude Code and Codex: messages, tool calls and their output",
    syntax: "Any form of a Russian or English word; \"a phrase\" in quotes; prefix* for the start of a word",
    searching: "Searching…",
    working: "searching…",
    empty: "Nothing found",
    empty_filtered: "Nothing found with these filters",
    unsupported: "This engine has no history search: it came in protocol 1.25. Update Navak",
    off: "The history search is off in the settings ([search] enabled = false)",
    failed: "The search failed: {reason}",
    failed_unsure: "The engine did not answer the search; try again",
    building: "The index is still being built: {files} files, {documents} places so far. Results may be incomplete",
    opening: "The index opens at the first search; results may come a moment later",
    index_error: "The last indexing pass failed: {why}",
    counted: "{shown} of {total}",
    loading_more: "Loading more…",
    f_agent: "Agent",
    f_project: "Project",
    f_tool: "Tool",
    f_period: "Period",
    any: "any",
    periods: ["all time", "today", "7 days", "30 days"],
    roles: ["you", "agent", "tool call", "tool output", "other"],
    no_project: "no project",
    today: "today {time}",
    yesterday: "yesterday {time}",
    rebuild_ask: "Rebuild the search index? It is thrown away and built again in the background; until then results are incomplete",
    rebuild_yes: "Rebuild",
    rebuild_no: "Leave as is",
    rebuild_started: "The index is being built again",
    opened_nearest: "This conversation is not among Navak's sessions: the latest session of its project opened",
    not_in_list: "This conversation and its project are not in the session list",
    open: "Open",
    keys: "↑↓ move · Enter open · PgDn more · Alt+A agent · Alt+P project · Alt+T tool · Alt+D period · Esc close",
};

/// Russian.
pub const HISTORY_SEARCH_RU: HistorySearchStrings = HistorySearchStrings {
    title: "Поиск по истории",
    placeholder: "Слова, \"фраза\" или начало*",
    list_label: "Найденные места прошлых сессий",
    hint: "Находит, где что-то говорилось в прошлых сессиях Claude Code и Codex: сообщения, вызовы инструментов и их вывод",
    syntax: "Любая форма русского или английского слова; \"фраза\" в кавычках; начало* — по началу слова",
    searching: "Ищу…",
    working: "ищу…",
    empty: "Ничего не найдено",
    empty_filtered: "С этими фильтрами ничего не найдено",
    unsupported: "У этого движка нет поиска по истории: он появился в протоколе 1.25. Обновите Navak",
    off: "Поиск по истории выключен в настройках ([search] enabled = false)",
    failed: "Поиск не удался: {reason}",
    failed_unsure: "Движок не ответил на поиск, попробуйте ещё раз",
    building: "Индекс ещё строится: пока {files} файлов, {documents} мест. Результаты могут быть неполными",
    opening: "Индекс откроется при первом поиске, результаты могут прийти чуть позже",
    index_error: "Последний проход индексации не удался: {why}",
    counted: "{shown} из {total}",
    loading_more: "Читаю ещё…",
    f_agent: "Агент",
    f_project: "Проект",
    f_tool: "Инструмент",
    f_period: "Период",
    any: "любой",
    periods: ["всё время", "сегодня", "7 дней", "30 дней"],
    roles: [
        "вы",
        "агент",
        "вызов инструмента",
        "вывод инструмента",
        "другое",
    ],
    no_project: "без проекта",
    today: "сегодня {time}",
    yesterday: "вчера {time}",
    rebuild_ask: "Перестроить индекс поиска? Он будет удалён и построен заново в фоне; пока строится, результаты неполные",
    rebuild_yes: "Перестроить",
    rebuild_no: "Оставить",
    rebuild_started: "Индекс строится заново",
    opened_nearest: "Этого разговора нет среди сессий Navak: открыта последняя сессия его проекта",
    not_in_list: "Ни этого разговора, ни его проекта нет в списке сессий",
    open: "Открыть",
    keys: "↑↓ — выбор · Enter — открыть · PgDn — ещё · Alt+A агент · Alt+P проект · Alt+T инструмент · Alt+D период · Esc — закрыть",
};
