//! Strings of the client replies, in both languages. They reach the view
//! through [`crate::i18n::Strings::replies`].

/// Strings of the client replies.
#[derive(Debug)]
pub struct RepliesStrings {
    /// The view's title.
    pub title: &'static str,
    /// The title with one session's replies.
    pub title_session: &'static str,
    /// The list is being read.
    pub loading: &'static str,
    /// No replies yet.
    pub empty: &'static str,
    /// How a reply is started.
    pub empty_hint: &'static str,
    /// The engine is too old.
    pub unsupported: &'static str,
    /// A row: `{recipient}` via `{channel}`.
    pub row: &'static str,
    /// Stage words: draft, approved, sending, sent, outcome unknown,
    /// verified, delivery failed, verify unknown.
    pub stages: [&'static str; 8],
    /// Step names, by step id: facts_listed, proofread, translated,
    /// owner_checked_facts, approved, sent, verified.
    pub steps: [&'static str; 7],
    /// Heading: the text.
    pub text: &'static str,
    /// Heading: the Russian translation.
    pub translation: &'static str,
    /// Heading: facts and sources.
    pub facts: &'static str,
    /// Heading: proofreading notes.
    pub notes: &'static str,
    /// No proofreading notes.
    pub no_notes: &'static str,
    /// Buttons: facts checked, proofread, edit, approve.
    pub actions: [&'static str; 4],
    /// Button: new reply.
    pub new: &'static str,
    /// Button: open the outbox.
    pub open_outbox: &'static str,
    /// The approved text waits in the outbox.
    pub in_outbox: &'static str,
    /// Problems in delivery: possible duplicate (`{n}` copies), not found,
    /// could not check.
    pub verify: [&'static str; 3],
    /// Already sent to this recipient within a day.
    pub duplicate: &'static str,
    /// The text changed: read again, look before approving.
    pub changed: &'static str,
    /// The engine refused: `{reason}`.
    pub refused: &'static str,
    /// A fact without a source: line `{n}`.
    pub fact_without_source: &'static str,
    /// A field is empty.
    pub missing: &'static str,
    /// Failed: `{reason}`.
    pub failed: &'static str,
    /// Form fields: channel, recipient, language, text, translation,
    /// facts, notes.
    pub fields: [&'static str; 7],
    /// Placeholder of the facts.
    pub facts_placeholder: &'static str,
    /// Form headings: new reply, new text.
    pub form_titles: [&'static str; 2],
    /// Form buttons: save, cancel.
    pub form_buttons: [&'static str; 2],
    /// Keys of the list.
    pub keys: &'static str,
    /// Keys of the form.
    pub form_keys: &'static str,
}

/// English.
pub const REPLIES_EN: RepliesStrings = RepliesStrings {
    title: "Client replies",
    title_session: "Replies of this session",
    loading: "Reading replies…",
    empty: "No replies yet",
    empty_hint: "N starts a reply of the open session: text, translation, facts with sources",
    unsupported: "The engine is too old for client replies: update Navak",
    row: "{recipient} · {channel}",
    stages: [
        "draft",
        "approved, in Outbox",
        "sending",
        "sent",
        "unknown whether it left",
        "arrived once",
        "delivery failed",
        "delivery not checked",
    ],
    steps: [
        "Facts with sources",
        "Proofread",
        "Russian translation",
        "Facts checked",
        "Approved",
        "Sent",
        "Arrived once",
    ],
    text: "Text",
    translation: "Russian translation",
    facts: "Facts and sources",
    notes: "Proofreading",
    no_notes: "Not proofread yet",
    actions: ["Facts checked", "Proofread", "Edit", "Approve"],
    new: "New reply",
    open_outbox: "Open Outbox",
    in_outbox: "Approved: the text waits in Outbox. It leaves only when you approve it there.",
    verify: [
        "Possible duplicate: several copies in the channel",
        "Message not found in the channel",
        "Could not check delivery",
    ],
    duplicate: "Already sent to this recipient within a day",
    changed: "The text changed: it was read again. Look before approving.",
    refused: "The engine refused: {reason}",
    fact_without_source: "Fact on line {n} has no source: write it as “claim | source”",
    missing: "Fill in the channel, recipient, language and text",
    failed: "Did not go: {reason}",
    fields: [
        "Channel",
        "Recipient",
        "Language",
        "Text",
        "Russian translation",
        "Facts",
        "Proofreading notes",
    ],
    facts_placeholder: "One per line: claim | source",
    form_titles: ["New reply", "New text"],
    form_buttons: ["Save", "Cancel"],
    keys: "↑↓ reply · F facts checked · R proofread · E edit · A approve · N new · O Outbox · Esc close",
    form_keys: "Tab next field · Ctrl+Enter save · Esc cancel",
};

/// Russian.
pub const REPLIES_RU: RepliesStrings = RepliesStrings {
    title: "Ответы клиентам",
    title_session: "Ответы этой сессии",
    loading: "Читаю ответы…",
    empty: "Ответов пока нет",
    empty_hint: "N — новый ответ открытой сессии: текст, перевод, факты с источниками",
    unsupported: "Движок слишком старый для ответов клиентам: обновите Navak",
    row: "{recipient} · {channel}",
    stages: [
        "черновик",
        "одобрен, в «Исходящих»",
        "отправляется",
        "отправлен",
        "неизвестно, ушёл ли",
        "дошёл один раз",
        "не доставлен",
        "доставка не проверена",
    ],
    steps: [
        "Факты с источниками",
        "Вычитано",
        "Перевод на русский",
        "Факты проверены",
        "Одобрено",
        "Отправлено",
        "Дошло один раз",
    ],
    text: "Текст",
    translation: "Перевод на русский",
    facts: "Факты и источники",
    notes: "Вычитка",
    no_notes: "Ещё не вычитано",
    actions: ["Факты проверены", "Вычитано", "Править", "Одобрить"],
    new: "Новый ответ",
    open_outbox: "Открыть «Исходящие»",
    in_outbox: "Одобрено: текст ждёт в «Исходящих». Уйдёт, только когда вы одобрите его там.",
    verify: [
        "Возможен дубль: в канале несколько копий",
        "Сообщение не найдено в канале",
        "Не удалось проверить доставку",
    ],
    duplicate: "Уже отправлено этому адресату за сутки",
    changed: "Текст изменился и перечитан. Посмотрите, прежде чем одобрять.",
    refused: "Движок отказал: {reason}",
    fact_without_source: "У факта в строке {n} нет источника: пишите «утверждение | источник»",
    missing: "Заполните канал, адресата, язык и текст",
    failed: "Не получилось: {reason}",
    fields: [
        "Канал",
        "Адресат",
        "Язык",
        "Текст",
        "Перевод на русский",
        "Факты",
        "Заметки вычитки",
    ],
    facts_placeholder: "По одному в строке: утверждение | источник",
    form_titles: ["Новый ответ", "Новый текст"],
    form_buttons: ["Сохранить", "Отмена"],
    keys: "↑↓ ответ · F факты проверены · R вычитано · E править · A одобрить · N новый · O исходящие · Esc закрыть",
    form_keys: "Tab следующее поле · Ctrl+Enter сохранить · Esc отмена",
};

/// The index of `stage` in [`RepliesStrings::stages`].
pub fn stage_index(stage: &str) -> Option<usize> {
    [
        "draft",
        "approved",
        "sending",
        "sent",
        "outcome_unknown",
        "verified",
        "delivery_failed",
        "verify_unknown",
    ]
    .iter()
    .position(|known| *known == stage)
}

/// The index of step `id` in [`RepliesStrings::steps`].
pub fn step_index(id: &str) -> Option<usize> {
    [
        "facts_listed",
        "proofread",
        "translated",
        "owner_checked_facts",
        "approved",
        "sent",
        "verified",
    ]
    .iter()
    .position(|known| *known == id)
}

/// The words for a delivery problem.
pub fn problem_text(s: &RepliesStrings, problem: &str) -> Option<&'static str> {
    match problem {
        "possible_duplicate" => Some(s.verify[0]),
        "not_found" | "id_mismatch" => Some(s.verify[1]),
        "channel_unavailable" | "no_sent_id" | "channel_gave_no_id" => Some(s.verify[2]),
        _ => None,
    }
}
