//! What the bot tells the owner, as a short summary.
//!
//! Telegram's servers see every message the bot sends, so a notification carries only a
//! summary: the session's short name (never a path), the kind of event, the class and
//! recipient of an outgoing item, and the first words of a text. Full texts, diffs, whole
//! commands and paths stay in the window. Every fragment is passed through the
//! [`TextFilter`] *before* it is cut, so a secret cannot slip through by being cut in half
//! where the redactor no longer recognises it; the send queue filters the whole message
//! once more.

use crate::actions::{
    ButtonAction, Decision, OutboxChoice, PermissionChoice, PromptRef, Risk, outbox_choices,
};
use crate::filter::TextFilter;

/// Words of a text kept in a summary.
pub const SUMMARY_WORDS: usize = 12;
/// Characters of a text kept in a summary.
pub const SUMMARY_CHARS: usize = 120;
/// Words of a tool call preview kept: enough to tell `git push` from `cargo test`, not
/// the whole command.
pub const PREVIEW_WORDS: usize = 3;
/// Characters of a session name, class or recipient.
pub const NAME_CHARS: usize = 40;
/// Most answer options of an agent question offered as buttons.
pub const MAX_OPTIONS: usize = 8;

/// Language of the bot's texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BotLang {
    /// Russian.
    #[default]
    Ru,
    /// English.
    En,
}

/// An engine event worth telling the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notification {
    /// Progress of a running turn; shown as one message that is edited in place.
    TurnStatus {
        /// The engine's session id.
        session_id: String,
        /// Session name.
        session: String,
        /// Current step, for example "running tests".
        status: String,
    },
    /// A turn ended.
    TurnFinished {
        /// The engine's session id.
        session_id: String,
        /// Session name.
        session: String,
        /// Whether it ended without an error.
        ok: bool,
        /// The agent's last answer; only its first words are sent.
        reply: Option<String>,
    },
    /// The agent asks the owner a question.
    AgentQuestion {
        /// The engine's session id.
        session_id: String,
        /// Session name.
        session: String,
        /// The engine's request id.
        request_id: String,
        /// The question; only its first words are sent.
        question: String,
        /// Answer options offered by the agent, one button each.
        options: Vec<String>,
        /// Explanations aligned with the options, shown with their labels.
        descriptions: Vec<String>,
    },
    /// The agent wants to run a tool that needs permission.
    PermissionRequest {
        /// The engine's session id.
        session_id: String,
        /// Session name.
        session: String,
        /// The engine's request id.
        request_id: String,
        /// Tool name.
        tool: String,
        /// The call's arguments (a command, a path); only the first words are sent.
        preview: String,
        /// Choices authorized for this request and its visible preview.
        choices: Vec<PermissionChoice>,
    },
    /// A new item with actionable buttons for an engine supporting Telegram decisions.
    NewOutbox {
        /// The engine's session id.
        session_id: String,
        /// Session name.
        session: String,
        /// The item.
        outbox_id: String,
        /// The revision the summary describes.
        revision: u32,
        /// Its class, for example "push" or "email".
        class: String,
        /// Its recipient in general terms, for example "origin/feature" or "client".
        recipient: String,
        /// The text to be sent; only its first words are shown.
        text: String,
        /// The classifier's verdict.
        risk: Risk,
    },
    /// A push to one owner-approved branch. Show the entire destination before offering Send.
    OwnerBranchPush {
        /// The engine's session id.
        session_id: String,
        /// Session name.
        session: String,
        /// The outbox entry and its displayed revision.
        outbox_id: String,
        /// The pinned revision.
        revision: u32,
        /// Verified repository name, exact branch and immutable commit.
        repository: String,
        /// Full branch name without the refs/heads prefix.
        branch: String,
        /// Full object identifier.
        commit: String,
    },
    /// A session failed.
    SessionError {
        /// The engine's session id.
        session_id: String,
        /// Session name.
        session: String,
        /// The error; only its first words are sent.
        error: String,
    },
}

impl Notification {
    /// The session the event belongs to.
    pub fn session_id(&self) -> &str {
        match self {
            Self::TurnStatus { session_id, .. }
            | Self::TurnFinished { session_id, .. }
            | Self::AgentQuestion { session_id, .. }
            | Self::PermissionRequest { session_id, .. }
            | Self::NewOutbox { session_id, .. }
            | Self::OwnerBranchPush { session_id, .. }
            | Self::SessionError { session_id, .. } => session_id,
        }
    }
}

/// A button before it gets its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedButton {
    /// Label (filtered again by the send queue).
    pub label: String,
    /// What it does.
    pub action: ButtonAction,
}

/// A notification turned into a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The text, already filtered and cut.
    pub text: String,
    /// Button rows.
    pub buttons: Vec<Vec<PlannedButton>>,
    /// The prompt the buttons answer.
    pub prompt: Option<PromptRef>,
    /// Without sound (progress, routine endings).
    pub silent: bool,
}

/// Fixed texts of the bot, in both languages.
#[derive(Debug, Clone, Copy)]
pub struct Texts {
    lang: BotLang,
}

macro_rules! texts {
    ($($name:ident => $ru:expr, $en:expr;)*) => {
        impl Texts {
            $(
                #[doc = concat!("“", $en, "”")]
                pub fn $name(&self) -> &'static str {
                    match self.lang {
                        BotLang::Ru => $ru,
                        BotLang::En => $en,
                    }
                }
            )*
        }
    };
}

texts! {
    working => "идёт ход", "working";
    finished => "ход закончен", "turn finished";
    failed => "ход закончился ошибкой", "turn failed";
    question => "вопрос агента", "the agent asks";
    permission => "нужно разрешение", "permission needed";
    outgoing => "новое в «Исходящих»", "new in Outgoing";
    high_risk => "отправить можно только в окне", "can be sent only from the window";
    session_error => "ошибка сессии", "session error";
    allow_once => "Разрешить один раз", "Allow once";
    deny => "Отклонить", "Deny";
    send => "Отправить", "Send";
    reject => "Отклонить", "Reject";
    postpone => "Отложить", "Postpone";
    applied => "Принято", "Done";
    already_decided => "Уже решено", "Already decided";
    refused => "Не принято, решите в окне", "Not accepted, decide in the window";
    expired => "Кнопка устарела", "This button has expired";
    unknown_button => "Кнопка недействительна", "This button is not valid";
    not_from_telegram => "Это решается только в окне Navak", "This is decided only in the Navak window";
    engine_failed => "Не удалось, проверьте окно Navak", "Failed, check the Navak window";
    unknown_outcome => "Результат уточните в окне Navak", "Check the result in the Navak window";
    marked_expired => "(устарело)", "(expired)";
    marked_decided => "(решено)", "(decided)";
    marked_postponed => "(отложено, запись ждёт в окне)", "(postponed, waiting in the window)";
    pick_session => "Выберите сессию:", "Pick a session:";
    no_sessions => "Открытых сессий нет", "No open sessions";
    session_picked => "Сообщения пойдут в сессию", "Messages now go to session";
    need_session => "Сначала выберите сессию: /sessions", "Pick a session first: /sessions";
    unknown_reply => "Не удалось определить сессию для этого ответа. Выберите сессию через /sessions и отправьте текст новым сообщением.", "I couldn't identify the session for this reply. Pick a session with /sessions and send the text as a new message.";
    delivered => "Отправлено в", "Sent to";
    no_such_session => "Сессия не найдена: /sessions", "Session not found: /sessions";
    forwarded_held => "Пересланное сообщение не отправлено агенту. Отправить как есть в", "The forwarded message was not given to the agent. Send it as is to";
    send_as_is => "Отправить как есть", "Send as is";
    forwarded_gone => "Пересланное сообщение уже недоступно", "The forwarded message is no longer available";
    voice_consent => "Для расшифровки отправьте новое голосовое после этого сообщения", "To transcribe a voice note, send a new one after this message";
    voice_preview => "Расшифровка для сессии", "Transcript for session";
    voice_edit => "Править", "Edit";
    voice_cancel => "Отмена", "Cancel";
    voice_reply => "Ответьте на это сообщение исправленным текстом", "Reply to this message with the corrected text";
    voice_cancelled => "Черновик отменён", "Draft cancelled";
    voice_failed => "Не удалось подготовить расшифровку", "Could not prepare a transcript";
    help => "Navak на связи. /sessions — выбрать сессию, затем пишите текст.", "Navak is listening. /sessions picks a session, then write your text.";
    cmd_sessions => "Список сессий", "List sessions";
    cmd_help => "Помощь", "Help";
}

impl Texts {
    /// Texts in `lang`.
    pub fn new(lang: BotLang) -> Self {
        Self { lang }
    }
}

/// `text` passed through `filter`, then cut to `words` words and `chars` characters, with
/// line breaks folded into spaces and `…` where something was cut.
pub fn excerpt(filter: &dyn TextFilter, text: &str, words: usize, chars: usize) -> String {
    let filtered = filter.filter(text);
    let all: Vec<&str> = filtered.split_whitespace().collect();
    let mut out = all
        .iter()
        .take(words)
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    let mut cut = all.len() > words;
    if out.chars().count() > chars {
        out = out.chars().take(chars).collect();
        cut = true;
    }
    if cut {
        out = format!("{}…", out.trim_end());
    }
    out
}

/// A session name as shown: the last part of anything that looks like a path, cut short.
pub fn short_name(filter: &dyn TextFilter, name: &str) -> String {
    let last = name
        .trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");
    let shown = excerpt(filter, last, usize::MAX, NAME_CHARS);
    if shown.is_empty() {
        "—".to_owned()
    } else {
        shown
    }
}

/// Turns notifications into messages.
#[derive(Debug, Clone, Copy)]
pub struct Notifier {
    texts: Texts,
}

impl Notifier {
    /// Messages in `lang`.
    pub fn new(lang: BotLang) -> Self {
        Self {
            texts: Texts::new(lang),
        }
    }

    /// The fixed texts.
    pub fn texts(&self) -> Texts {
        self.texts
    }

    /// The message for `notification`.
    pub fn render(&self, filter: &dyn TextFilter, notification: &Notification) -> Rendered {
        let t = self.texts;
        let summary = |text: &str| excerpt(filter, text, SUMMARY_WORDS, SUMMARY_CHARS);
        let head = |session: &str, what: &str| format!("«{}»: {what}", short_name(filter, session));
        let plain = |text: String, silent: bool| Rendered {
            text,
            buttons: Vec::new(),
            prompt: None,
            silent,
        };
        match notification {
            Notification::TurnStatus {
                session, status, ..
            } => plain(
                format!("{}\n{}", head(session, t.working()), summary(status)),
                true,
            ),
            Notification::TurnFinished {
                session, ok, reply, ..
            } => {
                let what = if *ok { t.finished() } else { t.failed() };
                let mut text = head(session, what);
                if let Some(reply) = reply.as_deref().map(summary).filter(|r| !r.is_empty()) {
                    text = format!("{text}\n{reply}");
                }
                plain(text, *ok)
            }
            Notification::SessionError { session, error, .. } => plain(
                format!("{}\n{}", head(session, t.session_error()), summary(error)),
                false,
            ),
            Notification::AgentQuestion {
                session,
                request_id,
                question,
                options,
                descriptions,
                ..
            } => {
                let buttons = options
                    .iter()
                    .take(MAX_OPTIONS)
                    .enumerate()
                    .filter_map(|(i, label)| {
                        let option = u8::try_from(i).ok()?;
                        Some(vec![PlannedButton {
                            label: excerpt(filter, label, 4, 30),
                            action: ButtonAction::Decide {
                                decision: Decision::Answer {
                                    request_id: request_id.clone(),
                                    option,
                                },
                                risk: None,
                            },
                        }])
                    })
                    .collect();
                let mut text = format!("{}\n{}", head(session, t.question()), summary(question));
                for (label, detail) in options.iter().zip(descriptions).take(MAX_OPTIONS) {
                    if !detail.is_empty() {
                        text.push_str(&format!(
                            "\n{} — {}",
                            excerpt(filter, label, 4, 30),
                            summary(detail)
                        ));
                    }
                }
                Rendered {
                    text,
                    buttons,
                    prompt: Some(PromptRef::Request(request_id.clone())),
                    silent: false,
                }
            }
            Notification::PermissionRequest {
                session,
                request_id,
                tool,
                preview,
                choices,
                ..
            } => {
                let button = |label: &str, choice| PlannedButton {
                    label: label.to_owned(),
                    action: ButtonAction::Decide {
                        decision: Decision::Permission {
                            request_id: request_id.clone(),
                            choice,
                        },
                        risk: None,
                    },
                };
                let call = format!(
                    "{}: {}",
                    excerpt(filter, tool, 1, NAME_CHARS),
                    excerpt(filter, preview, PREVIEW_WORDS, NAME_CHARS)
                );
                Rendered {
                    text: format!("{}\n{}", head(session, t.permission()), call.trim_end()),
                    buttons: vec![
                        choices
                            .iter()
                            .map(|choice| match choice {
                                PermissionChoice::AllowOnce => button(t.allow_once(), *choice),
                                PermissionChoice::Deny => button(t.deny(), *choice),
                            })
                            .collect(),
                    ],
                    prompt: Some(PromptRef::Request(request_id.clone())),
                    silent: false,
                }
            }
            Notification::NewOutbox {
                session,
                class,
                recipient,
                text,
                outbox_id,
                revision,
                risk,
                ..
            } => {
                let mut body = format!(
                    "{}\n{} → {}",
                    head(session, t.outgoing()),
                    excerpt(filter, class, 3, NAME_CHARS),
                    excerpt(filter, recipient, 4, NAME_CHARS)
                );
                if !text.is_empty() {
                    body.push('\n');
                    body.push_str(&summary(text));
                }
                self.outbox_card(body, outbox_id, *revision, *risk)
            }
            Notification::OwnerBranchPush {
                session,
                outbox_id,
                revision,
                repository,
                branch,
                commit,
                ..
            } => {
                let target = format!("{repository}\n{branch}\n{commit}");
                let visible = filter.filter(&target);
                let complete = visible == target
                    && target.len() <= 1024
                    && [repository, branch, commit]
                        .iter()
                        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()));
                let body = if complete {
                    format!("{}\ngit push → {target}", head(session, t.outgoing()))
                } else {
                    format!("{}\ngit push", head(session, t.outgoing()))
                };
                self.outbox_card(
                    body,
                    outbox_id,
                    *revision,
                    if complete { Risk::Low } else { Risk::High },
                )
            }
        }
    }

    fn outbox_card(
        &self,
        mut body: String,
        outbox_id: &str,
        revision: u32,
        risk: Risk,
    ) -> Rendered {
        let t = self.texts;
        let label = |choice| match choice {
            OutboxChoice::Send => t.send(),
            OutboxChoice::Reject => t.reject(),
            OutboxChoice::Postpone => t.postpone(),
        };
        let row = outbox_choices(risk)
            .iter()
            .map(|&choice| PlannedButton {
                label: label(choice).to_owned(),
                action: ButtonAction::Decide {
                    decision: Decision::Outbox {
                        outbox_id: outbox_id.to_owned(),
                        revision,
                        choice,
                    },
                    risk: Some(risk),
                },
            })
            .collect();
        if risk == Risk::High {
            body = format!("{body}\n{}", t.high_risk());
        }
        Rendered {
            text: body,
            buttons: vec![row],
            prompt: Some(PromptRef::Outbox(outbox_id.to_owned(), revision)),
            silent: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::PlainFilter;

    #[test]
    fn excerpt_cuts_words_and_characters() {
        let f = PlainFilter;
        assert_eq!(excerpt(&f, "one two\nthree", 2, 100), "one two…");
        assert_eq!(excerpt(&f, "one two", 5, 100), "one two");
        assert_eq!(excerpt(&f, "abcdef", 5, 3), "abc…");
    }

    #[test]
    fn short_name_drops_paths() {
        let f = PlainFilter;
        assert_eq!(short_name(&f, r"C:\Users\name\work\shop"), "shop");
        assert_eq!(short_name(&f, "/home/name/shop/"), "shop");
        assert_eq!(short_name(&f, "  "), "—");
    }

    #[test]
    fn permission_offers_only_allow_once_and_deny() {
        let n = Notifier::new(BotLang::En).render(
            &PlainFilter,
            &Notification::PermissionRequest {
                session_id: "s".into(),
                session: "shop".into(),
                request_id: "r".into(),
                tool: "Bash".into(),
                preview: "git push --force origin main".into(),
                choices: vec![PermissionChoice::AllowOnce, PermissionChoice::Deny],
            },
        );
        assert_eq!(n.buttons.concat().len(), 2);
        assert!(n.text.contains("git push --force…"));
        assert!(!n.text.contains("origin"));
    }
}
