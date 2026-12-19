//! Strings of the check by two agents, in both languages. They reach the
//! views through [`crate::i18n::Strings::review`].

/// Strings of the check.
#[derive(Debug)]
pub struct ReviewStrings {
    /// The header button and the card's title.
    pub title: &'static str,
    /// The button that asks for an estimate.
    pub check: &'static str,
    /// Tooltip of the header button while the engine has no reviews.
    pub unsupported: &'static str,
    /// The earlier runs' heading.
    pub history: &'static str,
    /// The list is being read.
    pub loading: &'static str,
    /// No earlier runs.
    pub no_runs: &'static str,
    /// The engine reads the diff.
    pub estimating: &'static str,
    /// The estimate: `{files}`, `{chars}`, `{turns}`, `{tokens}`.
    pub estimate: &'static str,
    /// Who checks: `{a}` finds, `{b}` checks.
    pub agents: &'static str,
    /// Both passes use one provider. Shown before spending its quota and in the report.
    pub single_provider: &'static str,
    /// Opens provider and model selection for the two passes.
    pub choose_models: &'static str,
    /// Labels for the finding and verification menus.
    pub reviewer_roles: [&'static str; 2],
    /// No connected provider supports this check.
    pub no_provider: &'static str,
    /// The engine returned a different account or model from the user's choice.
    pub choice_changed: &'static str,
    /// Which diff: the working tree.
    pub target_unstaged: &'static str,
    /// Which diff: the index.
    pub target_staged: &'static str,
    /// Which diff: against the base.
    pub target_base: &'static str,
    /// Time limit per turn: `{minutes}`.
    pub timeout: &'static str,
    /// Values like secrets were masked: `{n}`.
    pub redacted: &'static str,
    /// What the agents may do.
    pub read_only: &'static str,
    /// The input visible to a custom reviewer.
    pub diff_only: &'static str,
    /// The start button.
    pub start: &'static str,
    /// The start button after a start that got no answer.
    pub repeat: &'static str,
    /// The start is armed.
    pub confirm: &'static str,
    /// The start went.
    pub starting: &'static str,
    /// Running: `{round}` of 3, `{agent}` at work.
    pub running: &'static str,
    /// Running, between steps.
    pub running_idle: &'static str,
    /// Findings so far: `{n}`.
    pub found_so_far: &'static str,
    /// The cancel button.
    pub cancel: &'static str,
    /// The cancel went.
    pub cancelling: &'static str,
    /// The report is being read.
    pub report_loading: &'static str,
    /// The report holds no findings.
    pub no_findings: &'static str,
    /// The report's summary: `{n}` findings, `{confirmed}`, `{check}`.
    pub summary: &'static str,
    /// States of a run.
    pub state_running: &'static str,
    /// Done.
    pub state_done: &'static str,
    /// One agent failed.
    pub state_partial: &'static str,
    /// Both failed.
    pub state_failed: &'static str,
    /// Stopped.
    pub state_cancelled: &'static str,
    /// Unknown state.
    pub state_other: &'static str,
    /// Verdicts as words; the badge also carries a mark, not only a colour.
    pub verdict_valid: &'static str,
    /// INVALID.
    pub verdict_invalid: &'static str,
    /// UNCLEAR.
    pub verdict_unclear: &'static str,
    /// No verdict: the other agent failed.
    pub verdict_none: &'static str,
    /// The finding needs a person's check.
    pub needs_check: &'static str,
    /// Heading of the scenario.
    pub scenario: &'static str,
    /// Heading of how to reproduce.
    pub reproduce: &'static str,
    /// Heading of the evidence: `{agent}`.
    pub evidence: &'static str,
    /// Found by: `{agent}`.
    pub found_by: &'static str,
    /// Notes of the run: what went wrong or was dropped, `{list}`.
    pub notes: &'static str,
    /// The engine has no reviews.
    pub err_unsupported: &'static str,
    /// The estimate expired.
    pub err_gone: &'static str,
    /// The diff changed since the estimate.
    pub err_changed: &'static str,
    /// Two checks run already.
    pub err_limit: &'static str,
    /// The diff is too large.
    pub err_too_large: &'static str,
    /// Nothing to check.
    pub err_empty: &'static str,
    /// Not a git folder.
    pub err_not_a_repository: &'static str,
    /// An agent's CLI is missing.
    pub err_agent_missing: &'static str,
    /// No session in front.
    pub err_no_session: &'static str,
    /// The start's answer did not come.
    pub err_unsure: &'static str,
    /// Something else failed: `{reason}`.
    pub err_failed: &'static str,
    /// The keys of the list.
    pub keys_history: &'static str,
    /// The keys of the estimate.
    pub keys_estimate: &'static str,
    /// The keys of a run.
    pub keys_run: &'static str,
    /// The list's name for screen readers.
    pub list_label: &'static str,
    /// What each note kind means, in the order of
    /// [`crate::review::view::note_index`].
    pub note_words: [&'static str; 12],
}

/// English.
pub const REVIEW_EN: ReviewStrings = ReviewStrings {
    title: "Two-agent check",
    check: "Check with two agents",
    unsupported: "The engine is older than 1.20 and cannot check changes with two agents. Update Navak",
    history: "Earlier checks",
    loading: "Reading checks…",
    no_runs: "No checks of this session yet",
    estimating: "Reading the diff for an estimate…",
    estimate: "{files} files · {chars} characters · up to {turns} turns · about {tokens} tokens",
    agents: "{a} looks for problems, {b} checks each one",
    single_provider: "Both passes use one provider. There is no independent provider opinion.",
    choose_models: "Choose models",
    reviewer_roles: ["Find issues", "Verify findings"],
    no_provider: "No connected provider can run this check.",
    choice_changed: "The estimated provider or model differs from your choice. Request a new estimate.",
    target_unstaged: "Working tree",
    target_staged: "Index",
    target_base: "Against the base",
    timeout: "Up to {minutes} min a turn",
    redacted: "Values that look like secrets are masked: {n}",
    read_only: "Both agents only read: no edits, no commands, no web",
    diff_only: "Custom providers can read only the code in the selected diff.",
    start: "Start check",
    repeat: "Repeat start",
    confirm: "Press again to start: this spends the agents' limits",
    starting: "Starting…",
    running: "Round {round} of 3 · {agent} is working",
    running_idle: "Running…",
    found_so_far: "Findings so far: {n}",
    cancel: "Cancel check",
    cancelling: "Cancelling…",
    report_loading: "Reading the report…",
    no_findings: "Neither agent found a problem",
    summary: "{n} findings · {confirmed} confirmed · {check} to check yourself",
    state_running: "Running",
    state_done: "Done",
    state_partial: "Partial: one agent failed",
    state_failed: "Failed: both agents failed",
    state_cancelled: "Cancelled",
    state_other: "Unknown state",
    verdict_valid: "✓ VALID",
    verdict_invalid: "✗ INVALID",
    verdict_unclear: "? UNCLEAR",
    verdict_none: "– NO VERDICT",
    needs_check: "check yourself",
    scenario: "What breaks",
    reproduce: "How to reproduce",
    evidence: "Evidence from {agent}",
    found_by: "Found by {agent}",
    notes: "Dropped or failed: {list}",
    err_unsupported: "The engine is older than 1.20 and cannot check changes with two agents. Update Navak and restart the engine",
    err_gone: "The estimate expired or the engine restarted. Ask for a new estimate",
    err_changed: "The changes moved since the estimate. Ask for a new estimate",
    err_limit: "Two checks are running already. Wait for one to end",
    err_too_large: "The diff is larger than 256 KB: too much for one check",
    err_empty: "There is nothing to check: the diff is empty",
    err_not_a_repository: "The session's folder is not a git repository",
    err_agent_missing: "The CLI of one of the agents was not found, or the engine is stopping",
    err_no_session: "Open a session to check its changes",
    err_unsure: "No answer came: the check may have started. «Repeat start» starts nothing twice",
    err_failed: "The check did not go: {reason}",
    keys_history: "Ctrl+Alt+V new check · ↑↓ choose · Enter open · Esc close",
    keys_estimate: "Enter twice start · Esc back",
    keys_run: "↑↓ findings · Delete cancel · Esc back",
    list_label: "Findings of the check",
    note_words: [
        "agent failed",
        "timed out",
        "answer too large",
        "answer not in the asked form",
        "finding outside the diff",
        "malformed entry",
        "over the limit of findings",
        "verdict on an unknown finding",
        "INVALID without evidence",
        "permission requests refused",
        "other",
        "no text review from the selected model",
    ],
};

/// Russian.
pub const REVIEW_RU: ReviewStrings = ReviewStrings {
    title: "Проверка двумя агентами",
    check: "Проверить двумя агентами",
    unsupported: "Движок старше 1.20 и не умеет проверять изменения двумя агентами. Обновите Navak",
    history: "Прошлые проверки",
    loading: "Читаю проверки…",
    no_runs: "Эту сессию ещё не проверяли",
    estimating: "Читаю дифф для оценки…",
    estimate: "Файлов: {files} · знаков: {chars} · до {turns} ходов · около {tokens} токенов",
    agents: "{a} ищет проблемы, {b} проверяет каждую",
    single_provider: "Обе проверки у одного провайдера. Мнения второго провайдера нет.",
    choose_models: "Выбрать модели",
    reviewer_roles: ["Поиск проблем", "Проверка выводов"],
    no_provider: "Нет подключённых провайдеров для проверки.",
    choice_changed: "В расчёте другой провайдер или модель. Запросите расчёт заново.",
    target_unstaged: "Рабочая копия",
    target_staged: "Индекс",
    target_base: "От базы",
    timeout: "До {minutes} мин на ход",
    redacted: "Похожее на секреты скрыто: {n}",
    read_only: "Оба агента только читают: без правок, команд и сети",
    diff_only: "Сторонним провайдерам доступен только код из выбранных изменений.",
    start: "Запустить проверку",
    repeat: "Повторить запуск",
    confirm: "Нажмите ещё раз, чтобы запустить: проверка расходует лимиты агентов",
    starting: "Запускаю…",
    running: "Круг {round} из 3 · работает {agent}",
    running_idle: "Идёт проверка…",
    found_so_far: "Находок пока: {n}",
    cancel: "Отменить проверку",
    cancelling: "Отменяю…",
    report_loading: "Читаю отчёт…",
    no_findings: "Ни один агент не нашёл проблем",
    summary: "Находок: {n} · подтверждено: {confirmed} · проверить самому: {check}",
    state_running: "Идёт",
    state_done: "Готово",
    state_partial: "Частично: один агент не справился",
    state_failed: "Не вышло: оба агента не справились",
    state_cancelled: "Отменена",
    state_other: "Неизвестное состояние",
    verdict_valid: "✓ VALID",
    verdict_invalid: "✗ INVALID",
    verdict_unclear: "? UNCLEAR",
    verdict_none: "– БЕЗ ВЕРДИКТА",
    needs_check: "проверить самому",
    scenario: "Что ломается",
    reproduce: "Как воспроизвести",
    evidence: "Доказательство от {agent}",
    found_by: "Нашёл {agent}",
    notes: "Отброшено или сбой: {list}",
    err_unsupported: "Движок старше 1.20 и не умеет проверять изменения двумя агентами. Обновите Navak и перезапустите движок",
    err_gone: "Оценка устарела или движок перезапускался. Запросите новую оценку",
    err_changed: "Изменения сдвинулись после оценки. Запросите новую оценку",
    err_limit: "Уже идут две проверки. Дождитесь, пока одна закончится",
    err_too_large: "Дифф больше 256 КБ: слишком много для одной проверки",
    err_empty: "Проверять нечего: дифф пустой",
    err_not_a_repository: "Папка сессии не в git",
    err_agent_missing: "Не найден CLI одного из агентов, или движок останавливается",
    err_no_session: "Откройте сессию, чтобы проверить её изменения",
    err_unsure: "Ответ не пришёл: проверка могла запуститься. «Повторить запуск» второй не запустит",
    err_failed: "Проверка не запустилась: {reason}",
    keys_history: "Ctrl+Alt+V — новая проверка · ↑↓ — выбор · Enter — открыть · Esc — закрыть",
    keys_estimate: "Enter дважды — запустить · Esc — назад",
    keys_run: "↑↓ — находки · Delete — отменить · Esc — назад",
    list_label: "Находки проверки",
    note_words: [
        "агент упал",
        "вышло время",
        "ответ слишком большой",
        "ответ не по форме",
        "находка вне диффа",
        "запись не по схеме",
        "сверх предела находок",
        "вердикт по неизвестной находке",
        "INVALID без доказательства",
        "запросы разрешений отклонены",
        "другое",
        "выбранная модель не вернула текст ревью",
    ],
};
