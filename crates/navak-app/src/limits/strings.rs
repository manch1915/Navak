//! Strings of the subscription limits, in both languages. They reach the
//! views through [`crate::i18n::Strings::limits`].

/// Strings of the subscription limits.
#[derive(Debug)]
pub struct LimitsStrings {
    /// The disclosure's title and name for screen readers.
    pub title: &'static str,
    /// The status bar gauge's name for screen readers.
    pub gauge_label: &'static str,
    /// Claude Code, short.
    pub agent_claude: &'static str,
    /// Codex, short.
    pub agent_codex: &'static str,
    /// The five-hour window.
    pub five_hour: &'static str,
    /// The weekly window.
    pub week: &'static str,
    /// A gauge; `{agent}`, `{percent}`.
    pub gauge: &'static str,
    /// A gauge without a current share; `{agent}`.
    pub gauge_unknown: &'static str,
    /// A paused gauge that ends by itself; `{agent}`, `{time}`.
    pub gauge_paused_until: &'static str,
    /// A paused gauge only fresh data ends; `{agent}`.
    pub gauge_paused: &'static str,
    /// Below the warning threshold.
    pub state_normal: &'static str,
    /// Past the warning threshold.
    pub state_warning: &'static str,
    /// The queue waits.
    pub state_held: &'static str,
    /// Past the pause threshold while the engine does not hold the queue.
    pub state_paused_not_held: &'static str,
    /// Share used; `{percent}`.
    pub used: &'static str,
    /// The agent named no share.
    pub used_unknown: &'static str,
    /// Reset; `{time}`, `{left}`.
    pub resets: &'static str,
    /// The agent named no reset.
    pub resets_unknown: &'static str,
    /// The window reset since the value came.
    pub reset_passed: &'static str,
    /// Age; `{age}`.
    pub updated: &'static str,
    /// Age under a minute.
    pub updated_now: &'static str,
    /// Every value is old.
    pub stale: &'static str,
    /// When Claude's values come.
    pub claude_note: &'static str,
    /// When Codex's values come.
    pub codex_note: &'static str,
    /// A provider with neither quota nor spending data.
    pub no_data_provider: &'static str,
    /// No monetary total is reported for the account.
    pub no_spend: &'static str,
    /// The catalog could not be read.
    pub catalog_failed: &'static str,
    /// No agent reported anything.
    pub empty: &'static str,
    /// The first read has not answered.
    pub loading: &'static str,
    /// The engine is older than 1.26.
    pub unsupported: &'static str,
    /// The read failed; `{reason}`.
    pub failed: &'static str,
    /// The agent refused work.
    pub refused: &'static str,
    /// The queue goes on by itself; `{time}`, `{left}`.
    pub resume_at: &'static str,
    /// The queue goes on with fresh data.
    pub resume_on_data: &'static str,
    /// The thresholds; `{warn}`, `{pause}`.
    pub thresholds: &'static str,
    /// The thresholds when the queue is never held; `{warn}`.
    pub thresholds_no_pause: &'static str,
    /// The queue's line; `{time}`, `{agent}`.
    pub hold_until: &'static str,
    /// The queue's line when only fresh data ends the hold; `{agent}`.
    pub hold_open: &'static str,
    /// The queue's line when the window does not know the agent yet.
    pub hold_unknown: &'static str,
    /// `{n}` minutes.
    pub minutes: &'static str,
    /// `{h}` hours and `{m}` minutes.
    pub hours: &'static str,
    /// `{d}` days and `{h}` hours.
    pub days: &'static str,
    /// Under a minute.
    pub under_minute: &'static str,
    /// The read-again button.
    pub refresh: &'static str,
    /// The keys of the disclosure.
    pub keys: &'static str,
}

/// English.
pub const LIMITS_EN: LimitsStrings = LimitsStrings {
    title: "Limits and spending",
    gauge_label: "Subscription limits: open the details",
    agent_claude: "Claude",
    agent_codex: "Codex",
    five_hour: "5 hours",
    week: "Week",
    gauge: "{agent} {percent}%",
    gauge_unknown: "{agent} —",
    gauge_paused_until: "{agent} paused until {time}",
    gauge_paused: "{agent} paused",
    state_normal: "Within the limit",
    state_warning: "Close to the limit",
    state_held: "Queue held",
    state_paused_not_held: "At the limit; the queue is not held",
    used: "{percent}% used",
    used_unknown: "Share not reported",
    resets: "resets at {time}, in {left}",
    resets_unknown: "reset time not reported",
    reset_passed: "the window has reset; waiting for fresh data",
    updated: "updated {age} ago",
    updated_now: "updated just now",
    stale: "The data is old: it updates with the agent's next turn",
    claude_note: "Claude reports its limits only during a turn",
    codex_note: "Codex reports its limits along with its turns",
    no_data_provider: "Limits and spending · No data",
    no_spend: "Spending · No data",
    catalog_failed: "Could not read the provider list",
    empty: "No agent has reported its limits yet: they come with the first turn",
    loading: "Reading the limits…",
    unsupported: "The engine is older than protocol 1.26 and knows no limits; update the engine",
    failed: "Could not read the limits: {reason}",
    refused: "The agent refused work: the limit is used up",
    resume_at: "The queue goes on at {time}, in {left}",
    resume_on_data: "The queue goes on when fresh data shows room",
    thresholds: "Warning from {warn}%, the queue is held from {pause}%",
    thresholds_no_pause: "Warning from {warn}%; the queue is never held",
    hold_until: "Held until {time} — {agent} subscription limit",
    hold_open: "Held until fresh data shows room — {agent} subscription limit",
    hold_unknown: "Held — the agent's subscription limit",
    minutes: "{n} min",
    hours: "{h} h {m} min",
    days: "{d} d {h} h",
    under_minute: "under a minute",
    refresh: "Refresh",
    keys: "R refreshes · Esc closes",
};

/// Russian.
pub const LIMITS_RU: LimitsStrings = LimitsStrings {
    title: "Лимиты и расход",
    gauge_label: "Лимиты подписки: открыть подробности",
    agent_claude: "Claude",
    agent_codex: "Codex",
    five_hour: "5 часов",
    week: "Неделя",
    gauge: "{agent} {percent}%",
    gauge_unknown: "{agent} —",
    gauge_paused: "{agent}: пауза",
    gauge_paused_until: "{agent}: пауза до {time}",
    state_normal: "В пределах лимита",
    state_warning: "Близко к лимиту",
    state_held: "Очередь придержана",
    state_paused_not_held: "Лимит почти исчерпан; очередь не придерживается",
    used: "занято {percent}%",
    used_unknown: "Доля не сообщена",
    resets: "сброс в {time}, через {left}",
    resets_unknown: "время сброса не сообщено",
    reset_passed: "окно уже сброшено, ждём свежих данных",
    updated: "обновлено {age} назад",
    updated_now: "обновлено только что",
    stale: "Данные устарели: обновятся со следующим ходом агента",
    claude_note: "Claude сообщает лимиты только во время хода",
    codex_note: "Codex сообщает лимиты вместе со своими ходами",
    no_data_provider: "Лимиты и расход · Нет данных",
    no_spend: "Расход · Нет данных",
    catalog_failed: "Не удалось прочитать список провайдеров",
    empty: "Ни один агент ещё не сообщил лимиты: они придут с первым ходом",
    loading: "Читаю лимиты…",
    unsupported: "Движок старше протокола 1.26 и не знает лимитов; обновите движок",
    failed: "Не удалось прочитать лимиты: {reason}",
    refused: "Агент отказал в работе: лимит исчерпан",
    resume_at: "Очередь продолжится в {time}, через {left}",
    resume_on_data: "Очередь продолжится, когда свежие данные покажут запас",
    thresholds: "Предупреждение с {warn}%, очередь придерживается с {pause}%",
    thresholds_no_pause: "Предупреждение с {warn}%; очередь не придерживается",
    hold_until: "Придержано до {time} — лимит подписки {agent}",
    hold_open: "Придержано до свежих данных — лимит подписки {agent}",
    hold_unknown: "Придержано — лимит подписки агента",
    minutes: "{n} мин",
    hours: "{h} ч {m} мин",
    days: "{d} д {h} ч",
    under_minute: "меньше минуты",
    refresh: "Обновить",
    keys: "R — обновить · Esc — закрыть",
};
