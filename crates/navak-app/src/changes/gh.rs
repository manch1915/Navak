//! The git panel's GitHub row, without the interface: the pull request of
//! the session's branch (`gh.pr_view`), and "Create PR" and "Push", which
//! only put an entry in the outbox (`gh.pr_create`, `gh.push`, protocol
//! 1.40). Nothing leaves the machine from here: the owner approves the
//! entry in the outbox, like any outward action.

use navak_core::model::SessionId;
use navak_ipc::{GhPr, GhPrCreate, GhPush};

use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId, TailRefusal};
use crate::resources::{COMPAT_REQUESTS, GH_REQUESTS};

/// Longest title taken from the commit message, in characters.
const TITLE_CHARS: usize = 120;

/// What the row was asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GhAsk {
    /// Read the pull request.
    View,
    /// Put "create a pull request" in the outbox.
    CreatePr,
    /// Put "push the branch" in the outbox.
    Push,
}

/// What the row says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GhNote {
    /// The entry waits in the outbox for the owner's decision.
    Queued {
        /// What was asked.
        ask: GhAsk,
        /// The outbox entry.
        outbox_id: String,
    },
    /// The branch has no pull request (`not_found`).
    NoPr,
    /// `gh` did not start (`unavailable`).
    NoGh,
    /// The engine is older than protocol 1.40.
    Unsupported,
    /// The engine refused (`bad_request`, `conflict`): its words.
    Refused(String),
    /// The call failed.
    Failed(ActionError),
}

/// The row's model. See the module documentation.
#[derive(Debug, Default)]
pub struct GhRow {
    session: Option<SessionId>,
    pending: Option<(RequestId, GhAsk)>,
    pr: Option<GhPr>,
    note: Option<GhNote>,
    next_request: u64,
}

/// A pull request's title from the commit message: its first line, or
/// the branch's name.
pub fn title_of(message: &str, branch: Option<&str>) -> String {
    let first = message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let title = if first.is_empty() {
        branch.unwrap_or_default()
    } else {
        first
    };
    title.chars().take(TITLE_CHARS).collect()
}

impl GhRow {
    /// Nothing read.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether an answer is this row's.
    pub fn owns(request: RequestId) -> bool {
        (GH_REQUESTS..COMPAT_REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp, ask: GhAsk) -> Option<PanelRequest> {
        if self.pending.is_some() {
            return None;
        }
        self.next_request += 1;
        let request = RequestId(GH_REQUESTS + self.next_request);
        self.pending = Some((request, ask));
        self.note = None;
        Some(PanelRequest { request, op })
    }

    /// The pull request, once read.
    pub fn pr(&self) -> Option<&GhPr> {
        self.pr.as_ref()
    }

    /// What the row says.
    pub fn note(&self) -> Option<&GhNote> {
        self.note.as_ref()
    }

    /// What is under way.
    pub fn busy(&self) -> Option<GhAsk> {
        self.pending.map(|(_, ask)| ask)
    }

    /// The panel shows `session` now: what was read of another goes.
    pub fn follow(&mut self, session: Option<SessionId>) {
        if self.session != session {
            self.session = session;
            self.pending = None;
            self.pr = None;
            self.note = None;
        }
    }

    /// Reads the pull request of the session's branch.
    pub fn view(&mut self) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        self.ask(PanelOp::GhPrView(session), GhAsk::View)
    }

    /// Puts "create a pull request titled `title`" in the outbox.
    pub fn create_pr(&mut self, title: String) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        if title.trim().is_empty() {
            self.note = Some(GhNote::Refused(String::new()));
            return None;
        }
        let create = GhPrCreate {
            session_id: session,
            title,
            body: String::new(),
            base: None,
            draft: false,
            // `title_of` reads it from the commit message, which an agent may have written.
            title_from_commit: true,
        };
        self.ask(PanelOp::GhPrCreate(Box::new(create)), GhAsk::CreatePr)
    }

    /// Puts "push the current branch to `origin`" in the outbox.
    pub fn push(&mut self) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        let push = GhPush {
            session_id: session,
            remote: None,
            branch: None,
        };
        self.ask(PanelOp::GhPush(push), GhAsk::Push)
    }

    /// The engine answered.
    pub fn on_answer(&mut self, request: RequestId, outcome: Result<PanelReply, ActionError>) {
        let Some((asked, ask)) = self.pending else {
            return;
        };
        if asked != request {
            return;
        }
        self.pending = None;
        self.note = match outcome {
            Ok(PanelReply::GhPr(pr)) => {
                self.pr = Some(*pr);
                None
            }
            Ok(PanelReply::OutboxQueued(outbox_id)) => Some(GhNote::Queued { ask, outbox_id }),
            Ok(PanelReply::TailRefused { refusal, message }) => Some(match refusal {
                TailRefusal::NotFound if ask == GhAsk::View => {
                    self.pr = None;
                    GhNote::NoPr
                }
                TailRefusal::Unavailable => GhNote::NoGh,
                TailRefusal::Unsupported => GhNote::Unsupported,
                _ => GhNote::Refused(message),
            }),
            Ok(_) => Some(GhNote::Failed(ActionError::Failed)),
            Err(error) => Some(GhNote::Failed(error)),
        };
    }
}

/// Strings of the GitHub row.
#[derive(Debug)]
pub struct GhStrings {
    /// Heading of the row.
    pub heading: &'static str,
    /// Button: read the pull request.
    pub view: &'static str,
    /// Button: create a pull request.
    pub create: &'static str,
    /// Button: push.
    pub push: &'static str,
    /// The pull request: `#{n} {title}`.
    pub pr: &'static str,
    /// Its state and branches: `{state} · {head} → {base}`.
    pub pr_detail: &'static str,
    /// A draft.
    pub draft: &'static str,
    /// The create waits in the outbox: `{id}`.
    pub queued_pr: &'static str,
    /// The push waits in the outbox: `{id}`.
    pub queued_push: &'static str,
    /// No pull request for this branch.
    pub no_pr: &'static str,
    /// `gh` did not start.
    pub no_gh: &'static str,
    /// The engine is too old.
    pub unsupported: &'static str,
    /// The engine refused: `{reason}`.
    pub refused: &'static str,
    /// A pull request needs a title.
    pub no_title: &'static str,
    /// Failed: `{reason}`.
    pub failed: &'static str,
}

/// English.
pub const GH_EN: GhStrings = GhStrings {
    heading: "GitHub",
    view: "Pull request",
    create: "Create PR",
    push: "Push",
    pr: "#{n} {title}",
    pr_detail: "{state} · {head} → {base}",
    draft: "draft",
    queued_pr: "Pull request waiting in Outbox for your approval",
    queued_push: "Push waiting in Outbox for your approval",
    no_pr: "This branch has no pull request",
    no_gh: "gh did not start: install GitHub CLI and sign in",
    unsupported: "The engine is too old for GitHub: update Navak",
    refused: "The engine refused: {reason}",
    no_title: "Write the title in the commit message field first",
    failed: "Did not go: {reason}",
};

/// Russian.
pub const GH_RU: GhStrings = GhStrings {
    heading: "GitHub",
    view: "Pull request",
    create: "Создать PR",
    push: "Push",
    pr: "#{n} {title}",
    pr_detail: "{state} · {head} → {base}",
    draft: "черновик",
    queued_pr: "PR ждёт вашего одобрения в «Исходящих»",
    queued_push: "Push ждёт вашего одобрения в «Исходящих»",
    no_pr: "У этой ветки нет pull request",
    no_gh: "gh не запустился: установите GitHub CLI и войдите",
    unsupported: "Движок слишком старый для GitHub: обновите Navak",
    refused: "Движок отказал: {reason}",
    no_title: "Сначала напишите заголовок в поле сообщения коммита",
    failed: "Не получилось: {reason}",
};

/// The row's note in words, and whether it went wrong.
pub fn note_text(
    strings: &crate::i18n::Strings,
    note: &GhNote,
) -> (String, crate::panel_frame::Tone) {
    use crate::panel_frame::Tone;
    let s = &strings.changes.gh;
    match note {
        GhNote::Queued { ask, .. } => (
            if *ask == GhAsk::Push {
                s.queued_push
            } else {
                s.queued_pr
            }
            .to_owned(),
            Tone::Attention,
        ),
        GhNote::NoPr => (s.no_pr.to_owned(), Tone::Note),
        GhNote::NoGh => (s.no_gh.to_owned(), Tone::Failure),
        GhNote::Unsupported => (s.unsupported.to_owned(), Tone::Failure),
        GhNote::Refused(message) if message.is_empty() => (s.no_title.to_owned(), Tone::Failure),
        GhNote::Refused(message) => (s.refused.replace("{reason}", message), Tone::Failure),
        GhNote::Failed(error) => (
            s.failed.replace(
                "{reason}",
                crate::side_panel::view::reason(&strings.panels, *error),
            ),
            Tone::Failure,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> SessionId {
        SessionId("s".to_owned())
    }

    #[test]
    fn create_and_push_only_queue_outbox_entries_and_say_so() {
        let mut row = GhRow::new();
        assert_eq!(row.push(), None, "no session, nothing asked");
        row.follow(Some(session()));
        let Some(create) = row.create_pr(title_of("feat: thing\n\nbody", Some("feat/x"))) else {
            panic!("a create is asked");
        };
        let PanelOp::GhPrCreate(asked) = &create.op else {
            panic!("{:?}", create.op);
        };
        assert_eq!(asked.title, "feat: thing");
        assert_eq!(row.push(), None, "one call at a time");
        row.on_answer(
            create.request,
            Ok(PanelReply::OutboxQueued("o1".to_owned())),
        );
        assert_eq!(
            row.note(),
            Some(&GhNote::Queued {
                ask: GhAsk::CreatePr,
                outbox_id: "o1".to_owned()
            })
        );
        let Some(push) = row.push() else {
            panic!("a push is asked");
        };
        assert_eq!(push.op.method(), "gh.push");
        row.on_answer(push.request, Ok(PanelReply::OutboxQueued("o2".to_owned())));
        let Some(view) = row.view() else {
            panic!("a view is asked");
        };
        row.on_answer(
            view.request,
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::NotFound,
                message: String::new(),
            }),
        );
        assert_eq!(row.note(), Some(&GhNote::NoPr));
        assert!(GhRow::owns(view.request));
        assert_eq!(title_of("  \n", Some("feat/x")), "feat/x");
    }
}
