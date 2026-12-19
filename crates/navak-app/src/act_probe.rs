//! A check of the panel's session actions
//! (`navak-app --act=pick:Alpha,pin,rename:Новое имя,archive,undo,group:project,view:archived`).
//!
//! Once the first full list is in, each step runs the same handler its key
//! or menu item runs (`Ctrl+Alt+P`, `F2` and `Enter`, `Ctrl+Shift+A`,
//! `Ctrl+Z`, …). A step that asks the engine for something waits for the
//! answer and, on success, for the row to change through its
//! `summary.changed`, then prints one line:
//!
//! `ACT step=pin outcome=ok target="Alpha" pinned=true archived=false view=active grouping=state selected="Alpha" rows=4`
//!
//! A refusal prints `outcome=error:busy message="…"` with the sentence the
//! user sees. Steps: `first`, `next`, `previous`, `last`, `next-waiting`,
//! `pick:<part of a title>` (a click), `pick-id:<session id>` (a click on
//! the row of that session), `pin`, `archive` (back from the
//! archive in the archive view), `undo`, `rename:<title>` (field, text,
//! `Enter`), `edit:<title>` (field and text, left open), `read` (`Enter`),
//! `group:state|project`, `view:active|archived`, `menu` (`Shift+F10`),
//! `dump` (every shown row), `quit`. Titles cannot hold a comma.
//!
//! No input is synthesised and the window takes no focus. Without `quit`
//! the window stays open afterwards, so it can be photographed.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{App, Entity, Window};
use navak_core::model::{SessionId, SessionSummary};

use crate::engine::{ActionError, RequestId};
use crate::sessions::{Grouping, View};
use crate::sidebar::{
    NextWaitingSession, OpenSession, OpenSessionMenu, RenameConfirm, RenameSession,
    SelectFirstSession, SelectLastSession, SelectNextSession, SelectPreviousSession, Sidebar,
    ToggleArchive, ToggleArchiveView, ToggleGrouping, TogglePin, UndoArchive, failure_text,
};

/// Frames after a step before its result is read.
const SETTLE_FRAMES: u32 = 3;
/// How long an answer of the engine may take.
const ANSWER_WAIT: Duration = Duration::from_secs(15);
/// How long the row may take to change after a successful answer.
const CHANGE_WAIT: Duration = Duration::from_secs(5);

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActStep {
    /// `Home`.
    First,
    /// `Down`.
    Next,
    /// `Up`.
    Previous,
    /// `End`.
    Last,
    /// `Ctrl+Alt+A`.
    NextWaiting,
    /// A click on the first row whose title contains the text.
    Pick(String),
    /// A click on the row of the session with this id.
    PickId(String),
    /// `Ctrl+Alt+P`.
    Pin,
    /// `Ctrl+Shift+A`.
    Archive,
    /// `Ctrl+Z`.
    Undo,
    /// `F2`, the text, `Enter`.
    Rename(String),
    /// `F2` and the text, without `Enter`.
    Edit(String),
    /// `Enter` in the list.
    Read,
    /// The grouping, by `Ctrl+Alt+G` when it differs.
    Group(Grouping),
    /// The view, by `Ctrl+Alt+H` when it differs.
    View(View),
    /// `Shift+F10`.
    Menu,
    /// Prints every shown row.
    Dump,
    /// Closes the window.
    Quit,
}

impl ActStep {
    /// Parses one step, e.g. `pin` or `rename:Новое имя`.
    pub fn parse(text: &str) -> Option<Self> {
        let (name, arg) = match text.split_once(':') {
            Some((name, arg)) => (name, Some(arg)),
            None => (text, None),
        };
        Some(match (name, arg) {
            ("first", None) => Self::First,
            ("next", None) => Self::Next,
            ("previous", None) => Self::Previous,
            ("last", None) => Self::Last,
            ("next-waiting", None) => Self::NextWaiting,
            ("pick", Some(part)) if !part.is_empty() => Self::Pick(part.to_owned()),
            ("pick-id", Some(id)) if !id.is_empty() => Self::PickId(id.to_owned()),
            ("pin", None) => Self::Pin,
            ("archive", None) => Self::Archive,
            ("undo", None) => Self::Undo,
            ("rename", Some(title)) => Self::Rename(title.to_owned()),
            ("edit", Some(title)) => Self::Edit(title.to_owned()),
            ("read", None) => Self::Read,
            ("group", Some("state")) => Self::Group(Grouping::State),
            ("group", Some("overview")) => Self::Group(Grouping::Overview),
            ("group", Some("project")) => Self::Group(Grouping::Project),
            ("view", Some("active")) => Self::View(View::Active),
            ("view", Some("archived")) => Self::View(View::Archived),
            ("menu", None) => Self::Menu,
            ("dump", None) => Self::Dump,
            ("quit", None) => Self::Quit,
            _ => return None,
        })
    }

    /// Parses a comma-separated chain of steps.
    pub fn parse_chain(text: &str) -> Option<Vec<Self>> {
        text.split(',').map(Self::parse).collect()
    }

    fn name(&self) -> String {
        match self {
            Self::First => "first".to_owned(),
            Self::Next => "next".to_owned(),
            Self::Previous => "previous".to_owned(),
            Self::Last => "last".to_owned(),
            Self::NextWaiting => "next-waiting".to_owned(),
            Self::Pick(part) => format!("pick:{part}"),
            Self::PickId(id) => format!("pick-id:{id}"),
            Self::Pin => "pin".to_owned(),
            Self::Archive => "archive".to_owned(),
            Self::Undo => "undo".to_owned(),
            Self::Rename(title) => format!("rename:{title}"),
            Self::Edit(title) => format!("edit:{title}"),
            Self::Read => "read".to_owned(),
            Self::Group(grouping) => format!("group:{}", grouping_name(*grouping)),
            Self::View(view) => format!("view:{}", view_name(*view)),
            Self::Menu => "menu".to_owned(),
            Self::Dump => "dump".to_owned(),
            Self::Quit => "quit".to_owned(),
        }
    }

    fn run(&self, sidebar: &mut Sidebar, window: &mut Window, cx: &mut gpui_kit::Context<Sidebar>) {
        match self {
            Self::First => sidebar.select_first(&SelectFirstSession, window, cx),
            Self::Next => sidebar.select_next(&SelectNextSession, window, cx),
            Self::Previous => sidebar.select_previous(&SelectPreviousSession, window, cx),
            Self::Last => sidebar.select_last(&SelectLastSession, window, cx),
            Self::NextWaiting => sidebar.next_waiting(&NextWaitingSession, window, cx),
            Self::Pick(part) => {
                if !sidebar.pick(part, window, cx) {
                    println!("ACT note=\"no row contains {part}\"");
                }
            }
            Self::PickId(id) => {
                if !sidebar.pick_id(id, window, cx) {
                    println!("ACT note=\"no row of session {id}\"");
                }
            }
            Self::Pin => sidebar.toggle_pin(&TogglePin, window, cx),
            Self::Archive => sidebar.toggle_archive(&ToggleArchive, window, cx),
            Self::Undo => sidebar.undo_archive(&UndoArchive, window, cx),
            Self::Rename(title) => {
                sidebar.rename_session(&RenameSession, window, cx);
                sidebar.set_rename_text(title, window, cx);
                sidebar.rename_confirm(&RenameConfirm, window, cx);
            }
            Self::Edit(title) => {
                sidebar.rename_session(&RenameSession, window, cx);
                sidebar.set_rename_text(title, window, cx);
            }
            Self::Read => sidebar.open_session(&OpenSession, window, cx),
            Self::Group(grouping) => {
                if sidebar.grouping() != *grouping {
                    sidebar.toggle_grouping(&ToggleGrouping, window, cx);
                }
            }
            Self::View(view) => {
                if sidebar.view() != *view {
                    sidebar.toggle_archive_view(&ToggleArchiveView, window, cx);
                }
            }
            Self::Menu => sidebar.open_session_menu(&OpenSessionMenu, window, cx),
            Self::Dump | Self::Quit => {}
        }
    }
}

fn grouping_name(grouping: Grouping) -> &'static str {
    match grouping {
        Grouping::State => "state",
        Grouping::Project => "project",
        Grouping::Overview => "overview",
    }
}

fn view_name(view: View) -> &'static str {
    match view {
        View::Active => "active",
        View::Archived => "archived",
    }
}

/// What a step that asked the engine is waiting for.
struct Waiting {
    request: RequestId,
    asked_at: Instant,
    /// The answer and when it came.
    answered: Option<(Result<(), ActionError>, Instant)>,
}

struct State {
    steps: Vec<ActStep>,
    next: usize,
    started: bool,
    /// The selected session and its row before the step, to see the change.
    before: Option<(Option<SessionId>, Option<SessionSummary>)>,
    target: Option<SessionId>,
    waiting: Option<Waiting>,
}

/// The check; cheap to clone, shared with its frame callbacks.
#[derive(Clone)]
pub struct ActProbe(Rc<RefCell<State>>);

impl ActProbe {
    /// A check that runs `steps` in order.
    pub fn new(steps: Vec<ActStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            started: false,
            before: None,
            target: None,
            waiting: None,
        })))
    }

    /// Starts the steps once; later calls do nothing.
    pub fn start(&self, sidebar: Entity<Sidebar>, window: &Window) {
        if std::mem::replace(&mut self.0.borrow_mut().started, true) {
            return;
        }
        self.after_frames(SETTLE_FRAMES, sidebar, window, Self::run_step);
    }

    fn after_frames(
        &self,
        frames: u32,
        sidebar: Entity<Sidebar>,
        window: &Window,
        then: fn(&Self, Entity<Sidebar>, &mut Window, &mut App),
    ) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| {
            // Keep frames coming while waiting: nothing else may redraw.
            sidebar.update(cx, |_, cx| cx.notify());
            if frames == 0 {
                then(&this, sidebar, window, cx);
            } else {
                this.after_frames(frames - 1, sidebar, window, then);
            }
        });
    }

    fn current(&self) -> Option<ActStep> {
        let state = self.0.borrow();
        state.steps.get(state.next).cloned()
    }

    fn run_step(&self, sidebar: Entity<Sidebar>, window: &mut Window, cx: &mut App) {
        let Some(step) = self.current() else {
            println!("ACT done");
            return;
        };
        if step == ActStep::Quit {
            println!("ACT done");
            cx.quit();
            return;
        }
        let (requested, before, target) = sidebar.update(cx, |panel, cx| {
            let target = panel.selected_summary().map(|s| s.id.clone());
            let before = fingerprint(panel, target.as_ref());
            let last = panel.last_request();
            step.run(panel, window, cx);
            let made = panel
                .last_request()
                .filter(|request| Some(*request) != last);
            (made, before, target)
        });
        {
            let mut state = self.0.borrow_mut();
            state.before = Some(before);
            state.target = target;
            state.waiting = requested.map(|request| Waiting {
                request,
                asked_at: Instant::now(),
                answered: None,
            });
        }
        self.after_frames(SETTLE_FRAMES, sidebar, window, Self::check_step);
    }

    /// Waits for the answer and the row's change, then reports.
    fn check_step(&self, sidebar: Entity<Sidebar>, window: &mut Window, cx: &mut App) {
        let now = Instant::now();
        let ready = {
            let mut state = self.0.borrow_mut();
            let before = state.before.clone();
            let target = state.target.clone();
            match state.waiting.as_mut() {
                None => true,
                Some(waiting) => {
                    let panel = sidebar.read(cx);
                    if waiting.answered.is_none() {
                        waiting.answered = panel.outcome(waiting.request).map(|o| (o, now));
                    }
                    match waiting.answered {
                        None => now.duration_since(waiting.asked_at) > ANSWER_WAIT,
                        Some((Err(_), _)) => true,
                        Some((Ok(()), at)) => {
                            let changed = before.as_ref().is_none_or(|before| {
                                &fingerprint(panel, target.as_ref()) != before
                            });
                            changed || now.duration_since(at) > CHANGE_WAIT
                        }
                    }
                }
            }
        };
        if !ready {
            self.after_frames(1, sidebar, window, Self::check_step);
            return;
        }
        self.report(&sidebar, cx);
        self.0.borrow_mut().next += 1;
        self.run_step(sidebar, window, cx);
    }

    fn report(&self, sidebar: &Entity<Sidebar>, cx: &App) {
        let state = self.0.borrow();
        let Some(step) = state.steps.get(state.next) else {
            return;
        };
        let panel = sidebar.read(cx);
        if *step == ActStep::Dump {
            for summary in panel.shown_sessions() {
                println!(
                    "ACT row title=\"{}\" pinned={} archived={} waiting={}",
                    summary.title,
                    summary.pinned,
                    summary.archived,
                    summary.attention.is_some()
                );
            }
        }
        let outcome = match &state.waiting {
            None => "none".to_owned(),
            Some(waiting) => match waiting.answered {
                None => "timeout".to_owned(),
                Some((Ok(()), _)) => "ok".to_owned(),
                Some((Err(error), _)) => format!("error:{}", error_name(error)),
            },
        };
        let message = state
            .waiting
            .as_ref()
            .and_then(|waiting| match waiting.answered {
                Some((Err(error), _)) => panel.asked_action(waiting.request).map(|action| {
                    let (title, reason) = failure_text(panel.strings(), &action, error);
                    format!(" message=\"{title}: {reason}\"")
                }),
                _ => None,
            })
            .unwrap_or_default();
        // An undo selects the session it brought back; anything else acts
        // on the session that was selected.
        let target = match step {
            ActStep::Undo => panel.selected_summary(),
            _ => state
                .target
                .as_ref()
                .and_then(|id| panel.summary_of(id))
                .or_else(|| panel.selected_summary()),
        };
        // A session picked by id is named by id: on a real history the
        // title is the user's own text and stays out of the output.
        let name = |summary: &SessionSummary| match step {
            ActStep::PickId(_) => summary.id.to_string(),
            _ => summary.title.clone(),
        };
        let target = target.map_or_else(
            || "target=none".to_owned(),
            |s| {
                format!(
                    "target=\"{}\" pinned={} archived={} waiting={}",
                    name(s),
                    s.pinned,
                    s.archived,
                    s.attention.is_some()
                )
            },
        );
        let note = panel
            .rename_note()
            .map(|note| format!(" note=\"{note}\""))
            .unwrap_or_default();
        println!(
            "ACT step={} outcome={outcome}{message} {target} view={} grouping={} selected=\"{}\" rows={} renaming={} menu={}{note}",
            step.name(),
            view_name(panel.view()),
            grouping_name(panel.grouping()),
            panel
                .selected_summary()
                .map_or_else(|| "none".to_owned(), name),
            panel.shown_sessions().len(),
            panel.is_renaming(),
            panel.is_menu_open(),
        );
    }
}

/// What a step may change: the selection and the target row.
fn fingerprint(
    panel: &Sidebar,
    target: Option<&SessionId>,
) -> (Option<SessionId>, Option<SessionSummary>) {
    (
        panel.selected_summary().map(|s| s.id.clone()),
        target.and_then(|id| panel.summary_of(id)).cloned(),
    )
}

fn error_name(error: ActionError) -> &'static str {
    match error {
        ActionError::Busy => "busy",
        ActionError::NotFound => "not-found",
        ActionError::Rejected => "rejected",
        ActionError::Unavailable => "unavailable",
        ActionError::Failed => "failed",
        ActionError::Unknown => "unknown",
        ActionError::TooLarge => "too-large",
        ActionError::Lost => "lost",
        ActionError::IdTaken => "id-taken",
        ActionError::PickUnsupported => "pick-unsupported",
        ActionError::PickExpired => "pick-expired",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chains_parse_with_arguments_and_unknown_steps_are_refused() {
        assert_eq!(
            ActStep::parse_chain(
                "pick:Alpha,pin,rename:Новое имя,archive,undo,group:project,view:archived,quit"
            ),
            Some(vec![
                ActStep::Pick("Alpha".to_owned()),
                ActStep::Pin,
                ActStep::Rename("Новое имя".to_owned()),
                ActStep::Archive,
                ActStep::Undo,
                ActStep::Group(Grouping::Project),
                ActStep::View(View::Archived),
                ActStep::Quit,
            ])
        );
        assert_eq!(
            ActStep::parse("rename:"),
            Some(ActStep::Rename(String::new()))
        );
        assert_eq!(ActStep::parse("group:size"), None);
        assert_eq!(ActStep::parse("pin:x"), None);
        assert_eq!(ActStep::parse("pick:"), None);
        assert_eq!(
            ActStep::parse("pick-id:0b6c"),
            Some(ActStep::PickId("0b6c".to_owned()))
        );
        assert_eq!(ActStep::parse("pick-id:"), None);
    }
}
