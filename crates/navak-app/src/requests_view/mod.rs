//! The request card under the feed: what the agent of the open session asks
//! the user now, a permission or questions, and the ways to answer.
//!
//! The view is thin: which request is shown, what an answer is and whether
//! a press counts come from [`crate::requests`]. An answer goes to the
//! window as a [`RequestsRequest`], from there through the engine bridge,
//! and its outcome comes back by [`RequestsView::answer_done`].
//!
//! The card never takes focus by itself (`crate::requests::keys`): its keys
//! work only while focus is inside it, so `Enter` typed into the message
//! field goes to the field whatever the card shows. A card that has just
//! appeared takes no press, click or held key for
//! [`crate::requests::guard::ACTIVATION_DELAY`], and neither does one whose
//! window has just come back to the front. After a lost link, and after
//! another session is selected, the card takes nothing until the engine's
//! fresh list says what is still open. A click counts only on the showing of
//! the request its press went down on: the card's elements take new
//! identities with every showing, so no gesture carries to the next card.
//! `Enter` or `Space` on a focused button presses that button.
//!
//! A permission request whose announcement left its input out (over 64 KiB)
//! is read whole in the background (`requests.input`, protocol 1.13) while
//! its card is on screen: until the input is there the card says it is
//! loading and offers refusing only; once it is, the card shows it like any
//! other and holds presses back again, since what it shows has changed. A
//! read the card gave up on (another request or session came on screen)
//! is ignored when it answers.

pub mod probe;
pub mod strings;
#[cfg(test)]
mod ui_tests;

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::questionnaire::{
    Questionnaire, QuestionnaireActions, QuestionnaireAnswer, QuestionnaireChoice,
    QuestionnaireChoiceDefinition, QuestionnaireChoices, QuestionnaireError, QuestionnaireEvent,
    QuestionnaireInput, QuestionnaireInputDefinition, QuestionnaireItem,
    QuestionnaireItemDefinition, QuestionnaireNext, QuestionnairePrevious, QuestionnaireProgress,
    QuestionnaireShortcutMode, QuestionnaireState, QuestionnaireSubmission, QuestionnaireSubmit,
};
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable as _, InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, canvas, div, rems, uniform_list,
};
use navak_core::model::SessionId;
use navak_core::request::{PendingRequest, RequestAnswer, RequestId, RequestKind};

use crate::diff::{DiffDoc, DiffInput};
use crate::engine::{
    ANSWER_REQUESTS, ActionError, ActionRequest, Answer, LinkState, MESSAGE_REQUESTS,
    RequestId as ActionId, SessionAction,
};
use crate::feed_view::ink::{Ink, px_f};
use crate::i18n::Strings;
use crate::requests::answer::{
    Destination, Incomplete, PermissionChoice, Picked, Question, Reach, RememberChoice, Subject,
    blocked, permission_answer, question_answer, questions, remember_answer, remember_options,
    remember_reach, session_rule, subject,
};
use crate::requests::confirm::{Confirm, Press};
use crate::requests::display::{Lines, visible};
use crate::requests::guard::Guard;
use crate::requests::input::{InputFailure, InputFetch, InputTicket, left_out};
use crate::requests::keys::{
    CARD_CONTEXT, CardAction, Focus, Scope, TO_CARD, action_for, card_key, digit_for, keys_for,
};
use crate::requests::shown::{
    Edit, Heading, InputLines, ShownLine, columns_for, input_lines, wrap,
};
use crate::requests::{EntryState, Notice, Requests};
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems};

/// The widest the card gets; it lines up with the message field.
const CARD_MAX_PX: u16 = crate::feed_view::row::COLUMN_PX;
/// Lines of the input viewer in view at once; past them it scrolls.
const VIEW_LINES: usize = 14;
/// The size of the input viewer's text, in pixels.
const INPUT_TEXT_PX: f32 = 12.5;
/// Room on either side of a line of the input viewer.
const INPUT_ROW_INSET_PX: u16 = 12;
/// The tallest a block of input text gets; past it the block scrolls.
const BLOCK_MAX_PX: u16 = 240;
/// The card's buttons, in the order they are drawn.
const BUTTONS: [CardAction; 9] = [
    CardAction::AllowOnce,
    CardAction::AllowSession,
    CardAction::AllowAlways,
    CardAction::Deny,
    CardAction::Cancel,
    CardAction::RememberAllowSession,
    CardAction::RememberAllowProject,
    CardAction::RememberDenySession,
    CardAction::RememberDenyProject,
];

gpui_kit::actions!(
    requests,
    [
        /// Moves focus to the request card of the open session.
        FocusRequest,
    ]
);

/// Registers the window's key to the card. Call once after `gpui_kit::init`.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        TO_CARD,
        FocusRequest,
        Some(crate::sidebar::WINDOW_CONTEXT),
    )]);
}

/// An answer for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct RequestsRequest(pub ActionRequest);

/// Focus leaves the card (`Esc`, or its last request closed while it had
/// focus); the window puts it into the message field.
#[derive(Clone, Copy, Debug)]
pub struct RequestsLeave;

/// What the window shows of the requests changed (the counter in the
/// status bar).
#[derive(Clone, Copy, Debug)]
pub struct RequestsChanged;

impl EventEmitter<RequestsRequest> for RequestsView {}
impl EventEmitter<RequestsLeave> for RequestsView {}
impl EventEmitter<RequestsChanged> for RequestsView {}

/// The questions on screen and their widget state.
struct QuestionCard {
    request: RequestId,
    questions: Vec<Question>,
    state: Option<Entity<QuestionnaireState>>,
    _subscription: Option<Subscription>,
}

/// The edit of the shown request: its two sides and, once computed, its
/// diff.
struct EditDiff {
    request: RequestId,
    input: DiffInput,
    doc: Option<DiffDoc>,
    /// Set when the request leaves the card: a diff computed in the
    /// background stops.
    cancel: Arc<AtomicBool>,
    _task: Option<Task<()>>,
}

/// The request card. See the module documentation.
pub struct RequestsView {
    strings: &'static Strings,
    model: Requests,
    session: Option<SessionId>,
    guard: Guard,
    focus_handle: FocusHandle,
    reason: Entity<InputState>,
    question: Option<QuestionCard>,
    diff: Option<EditDiff>,
    /// What the shown permission request is about, read once per request.
    subject: Option<(RequestId, Subject)>,
    /// The lines of the input viewer for the shown request.
    lines: Option<(RequestId, Arc<InputLines>)>,
    /// The viewer's rows: the lines cut to its width in columns.
    rows: Option<(RequestId, usize, Arc<Vec<ShownLine>>)>,
    /// The viewer's width in pixels, as last laid out.
    viewer_width: Option<f32>,
    /// The buttons' focus, so a key on a focused button presses it.
    buttons: Vec<(CardAction, FocusHandle)>,
    /// The link to the engine, as the window last heard it.
    link: LinkState,
    /// When the buttons were last set to turn on, so it is set once.
    ready_scheduled: Option<Instant>,
    /// Answers on their way, by the bridge's request id.
    tickets: HashMap<ActionId, crate::requests::AnswerTicket>,
    /// Reads of left-out inputs on their way, by the bridge's request id:
    /// the session and request each is for.
    fetches: HashMap<ActionId, (SessionId, RequestId, InputTicket)>,
    next_request: u64,
    /// Answers the engine took, for the check.
    answered: u64,
    /// Presses the guard turned away, for the check.
    turned_away: u64,
    /// The shown request, to tell when it changes.
    shown: Option<RequestId>,
    /// The shown request's content changed: the guard's clock starts again
    /// when the card is next drawn with it, so the time spent laying out a
    /// large input does not count towards the hold.
    rearm_on_render: bool,
    /// Redraws the waiting time once a second while a card is shown.
    ticker: Option<Task<()>>,
    probe: Option<probe::RequestsProbe>,
    /// Masks secrets in the shown input (`crate::secrets`); off when the
    /// owner switched masking off.
    masker: crate::secrets::Masker,
    /// The engine keeps tool rules (protocol 1.27): "remember" is offered.
    rules_supported: bool,
    /// A lasting answer pressed once on the keyboard, waiting for the
    /// second press (`crate::requests::confirm`).
    confirm: Confirm,
    /// Secrets masked in the shown input, for the card's note.
    masked: usize,
    /// Whether focus was on the card when it was last drawn: focus coming
    /// in holds presses back again, as a new card does.
    had_focus: bool,
    /// Added to the clock: tests stand the card past its hold without
    /// waiting.
    clock_skew: Duration,
    _subscriptions: Vec<Subscription>,
}

impl RequestsView {
    /// No requests, no session.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let reason = cx
            .new(|cx| InputState::new(window, cx).placeholder(strings.requests.reason_placeholder));
        let subscription = cx.subscribe_in(&reason, window, Self::on_reason);
        let masking = cx.observe_global::<crate::secrets::Redaction>(|this, cx| {
            this.masker = crate::secrets::Redaction::masker(cx, this.strings.secrets.lang);
            this.rebuild_lines();
            cx.notify();
        });
        Self {
            strings,
            model: Requests::new(),
            session: None,
            guard: Guard::new(),
            focus_handle: cx.focus_handle(),
            reason,
            question: None,
            diff: None,
            subject: None,
            lines: None,
            rows: None,
            viewer_width: None,
            buttons: BUTTONS
                .iter()
                .map(|action| (*action, cx.focus_handle()))
                .collect(),
            link: LinkState::Connecting,
            ready_scheduled: None,
            tickets: HashMap::new(),
            fetches: HashMap::new(),
            next_request: 0,
            answered: 0,
            turned_away: 0,
            shown: None,
            rearm_on_render: false,
            ticker: None,
            probe: None,
            masker: crate::secrets::Redaction::masker(cx, strings.secrets.lang),
            rules_supported: false,
            confirm: Confirm::new(),
            masked: 0,
            had_focus: false,
            clock_skew: Duration::ZERO,
            _subscriptions: vec![subscription, masking],
        }
    }

    /// The card's clock: the time its guard and the second press of a
    /// lasting answer are measured by.
    fn now(&self) -> Instant {
        Instant::now() + self.clock_skew
    }

    /// Moves the card's clock on by `by`, for tests that would otherwise
    /// wait out the hold.
    #[cfg(test)]
    pub(crate) fn advance_clock(&mut self, by: Duration) {
        self.clock_skew += by;
    }

    /// The lasting answer waiting for its second press, for the check.
    pub fn confirming(&self) -> Option<CardAction> {
        self.confirm.armed(self.now())
    }

    /// Arms the check (`--requests-act=…`); it starts once a card shows.
    pub fn arm(&mut self, probe: Option<probe::RequestsProbe>) {
        self.probe = probe;
    }

    /// Whether an outcome of the bridge belongs to an answer.
    pub fn owns(request: ActionId) -> bool {
        (ANSWER_REQUESTS..MESSAGE_REQUESTS).contains(&request.0)
    }

    /// Moves the request ids up by `base`, before the first: each pane of a
    /// split window has a range of its own (`crate::split::request_base`).
    pub fn set_request_base(&mut self, base: u64) {
        self.next_request += base;
    }

    /// The model, for the window and the check.
    pub fn model(&self) -> &Requests {
        &self.model
    }

    /// The session whose request the card shows.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// Answers the engine took, for the check.
    pub fn answered(&self) -> u64 {
        self.answered
    }

    /// Presses and clicks the guard turned away, for the check.
    pub fn turned_away(&self) -> u64 {
        self.turned_away
    }

    /// Whether a press now would count.
    pub fn armed(&self) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|id| self.guard.allows(id, self.now(), false))
    }

    /// The reason field, for the check.
    pub fn reason(&self) -> &Entity<InputState> {
        &self.reason
    }

    /// The questions' widget state, for the check.
    pub fn questionnaire(&self) -> Option<&Entity<QuestionnaireState>> {
        self.question.as_ref().and_then(|card| card.state.as_ref())
    }

    /// Whether the engine keeps tool rules: the card offers "remember" only
    /// then, since an older engine would drop it unsaid.
    pub fn set_rules_supported(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.rules_supported != on {
            self.rules_supported = on;
            cx.notify();
        }
    }

    /// The link to the engine, as the window shows it.
    pub fn link(&self) -> &LinkState {
        &self.link
    }

    /// Shows the card of `session`. A card seen again is new to the eye:
    /// the guard holds it back as if it had just appeared, and what it
    /// knows of the session's requests was cached while the session was in
    /// the background. Returns `true` when the window must ask the engine
    /// for the requests: the card takes nothing until they arrive.
    pub fn set_session(
        &mut self,
        session: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session == session {
            return false;
        }
        self.session = session;
        self.shown = None;
        let read = self.guard.session_selected(self.now());
        self.sync(window, cx);
        read && self.session.is_some()
    }

    /// The link to the engine changed. While it is not up the card takes
    /// nothing, and once it is back, nothing until a fresh list arrives:
    /// the request on the card may have closed or been answered meanwhile.
    pub fn set_link(&mut self, link: &LinkState, cx: &mut Context<Self>) {
        if &self.link == link {
            return;
        }
        self.link = link.clone();
        self.guard
            .link_changed(matches!(link, LinkState::Connected { .. }));
        cx.notify();
    }

    /// The window became active (`true`) or not. Back at the front, the
    /// card holds presses back again: they were aimed at another window.
    pub fn window_activated(&mut self, active: bool, cx: &mut Context<Self>) {
        if !active {
            return;
        }
        self.guard.window_activated(self.now());
        self.schedule_ready(cx);
        cx.notify();
    }

    /// The engine's full list.
    pub fn apply_list(
        &mut self,
        list: Vec<PendingRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.replace(list);
        self.guard.list_arrived(self.now());
        self.sync(window, cx);
    }

    /// `request.opened`.
    pub fn on_opened(
        &mut self,
        request: PendingRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.opened(request) {
            self.sync(window, cx);
        }
    }

    /// `request.closed`.
    pub fn on_closed(
        &mut self,
        session: &SessionId,
        id: &RequestId,
        reason: navak_core::request::RequestClosed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.closed(session, id, reason) {
            self.sync(window, cx);
        }
    }

    /// The session is gone.
    pub fn forget(&mut self, session: &SessionId, window: &mut Window, cx: &mut Context<Self>) {
        self.model.forget_session(session);
        self.sync(window, cx);
    }

    /// What the engine said to an answer.
    pub fn answer_done(
        &mut self,
        request: ActionId,
        outcome: Result<(), ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, id, ticket)) = self.fetches.remove(&request) {
            // A read succeeds as `Update::RequestInput`; only a failure
            // comes here.
            if let Err(error) = outcome
                && self.model.input_failed(ticket, error).is_some()
            {
                tracing::info!(?error, "the input of a request could not be read");
                if self.shown.as_ref() == Some(&id) {
                    cx.notify();
                }
            }
            return;
        }
        let Some(ticket) = self.tickets.remove(&request) else {
            return;
        };
        if outcome.is_ok() {
            self.answered += 1;
        }
        self.model.finish(ticket, outcome);
        self.sync(window, cx);
    }

    /// The whole input of a request arrived (`requests.input`). It is
    /// taken only for the read the card still waits for, of that request in
    /// that session; then the card shows it and arms anew.
    pub fn input_arrived(
        &mut self,
        request: ActionId,
        session: &SessionId,
        input: navak_ipc::RequestInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((asked_session, id, ticket)) = self.fetches.remove(&request) else {
            return;
        };
        if &asked_session != session || input.request_id != id {
            tracing::warn!("an input came for another request than the one asked for");
            self.model.abandon_input(ticket);
            return;
        }
        if !self.model.input_arrived(ticket, &id, input.input) {
            return;
        }
        if self.shown.as_ref() == Some(&id) {
            self.refresh_shown(window, cx);
        }
    }

    /// The shown request's content changed (its input arrived): what the
    /// card shows is read again, and presses are held back again.
    fn refresh_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.shown_request().cloned() else {
            return;
        };
        self.load_content(&request, window, cx);
        self.guard.content_changed(self.now());
        self.rearm_on_render = true;
        cx.notify();
    }

    /// Reads the whole input of the shown request when its announcement
    /// left it out and no read is under way or done.
    fn fetch_input(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(id)) = (self.session.clone(), self.shown.clone()) else {
            return;
        };
        let Some(ticket) = self.model.begin_input(&session, &id) else {
            return;
        };
        self.next_request += 1;
        let action = ActionId(ANSWER_REQUESTS + self.next_request);
        self.fetches
            .insert(action, (session.clone(), id.clone(), ticket));
        cx.emit(RequestsRequest(ActionRequest {
            request: action,
            session,
            action: SessionAction::RequestInput(id),
        }));
    }

    /// Gives up reads for requests other than the one shown: their answers
    /// land nowhere, and a request is read anew when it is shown again.
    fn abandon_other_fetches(&mut self) {
        let shown = self.shown.clone();
        let model = &mut self.model;
        self.fetches.retain(|_, (session, id, ticket)| {
            let keep = shown.as_ref() == Some(id)
                && model.current(session).map(|e| &e.request.id) == Some(id);
            if !keep {
                model.abandon_input(*ticket);
            }
            keep
        });
    }

    /// Where the read of the shown request's input stands, for the card and
    /// the check: `None` when its input came with it.
    pub fn input_state(&self) -> Option<Option<InputFetch>> {
        let request = self.shown_request()?;
        left_out_or_read(request, self.model.input_fetch(&request.id))
    }

    /// The card's focus, for the split window to tell which pane the user
    /// works in.
    pub fn focus(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Whether focus is inside the card.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    /// Moves focus into the card; `false` when there is no card.
    pub fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        if self.model.current(session).is_none() {
            return false;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
        true
    }

    /// Brings the view in step with the model after any change: the shown
    /// request, the guard's clock, the questions' widget, the diff.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.now();
        let current = self
            .session
            .as_ref()
            .and_then(|session| self.model.current(session))
            .map(|entry| entry.request.clone());
        let changed = current.as_ref().map(|r| &r.id) != self.shown.as_ref();
        self.guard.show(current.as_ref().map(|r| &r.id), now);
        if changed {
            self.confirm.reset();
            let had_focus = self.has_focus(window, cx);
            self.shown = current.as_ref().map(|r| r.id.clone());
            self.reason
                .update(cx, |reason, cx| reason.set_value("", window, cx));
            match &current {
                Some(request) => self.load_content(request, window, cx),
                None => self.clear_content(),
            }
            match &current {
                // The next request of the session keeps the focus the
                // last one had: the user is answering them in a row.
                Some(_) if had_focus => window.focus(&self.focus_handle, cx),
                Some(_) => {}
                None if had_focus => cx.emit(RequestsLeave),
                None => {}
            }
        }
        self.abandon_other_fetches();
        self.fetch_input(cx);
        self.schedule_ready(cx);
        self.ticker = match (&current, self.ticker.take()) {
            (None, _) => None,
            (Some(_), Some(ticker)) => Some(ticker),
            (Some(_), None) => Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })),
        };
        cx.emit(RequestsChanged);
        cx.notify();
    }

    /// Forgets what the card showed of the last request.
    fn clear_content(&mut self) {
        self.question = None;
        if let Some(diff) = self.diff.take() {
            diff.cancel.store(true, Ordering::Relaxed);
        }
        self.subject = None;
        self.lines = None;
        self.rows = None;
    }

    /// Reads what the card shows of `request`: its questions, or what a
    /// permission is about, its edit and the viewer's lines.
    fn load_content(
        &mut self,
        request: &PendingRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_content();
        if request.kind == RequestKind::Question {
            self.question = Some(self.question_card(request, window, cx));
        } else {
            self.subject = Some((request.id.clone(), subject(request)));
            self.diff = self.edit_diff(request, cx);
            self.rebuild_lines();
        }
    }

    /// Redraws the card when its buttons turn on, once per moment.
    fn schedule_ready(&mut self, cx: &mut Context<Self>) {
        let Some(ready) = self.guard.ready_at() else {
            return;
        };
        let now = self.now();
        if ready <= now || self.ready_scheduled == Some(ready) {
            return;
        }
        self.ready_scheduled = Some(ready);
        let wait = ready.saturating_duration_since(now) + Duration::from_millis(10);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Why the shown permission request cannot be allowed from the card:
    /// the card does not have the whole input the call would run with.
    fn blocked(&self) -> Option<Incomplete> {
        let shown = self.shown.as_ref()?;
        // Unread or read for another request: nothing is shown, so nothing
        // may be allowed.
        let Some((_, what)) = self.subject.as_ref().filter(|(id, _)| id == shown) else {
            return Some(Incomplete::TooLong);
        };
        blocked(what)
    }

    /// The edit of `request`: compared at once when small, else in the
    /// background while the viewer shows both sides whole.
    fn edit_diff(&mut self, request: &PendingRequest, cx: &mut Context<Self>) -> Option<EditDiff> {
        if self.blocked().is_some() {
            return None;
        }
        let input = DiffInput::from_edit(&request.input, None)?;
        let cancel = Arc::new(AtomicBool::new(false));
        if crate::diff::in_frame(&input) {
            let doc = crate::diff::compute(&input, &cancel).ok();
            return Some(EditDiff {
                request: request.id.clone(),
                input,
                doc,
                cancel,
                _task: None,
            });
        }
        let task = input.too_large().is_none().then(|| {
            let job = input.clone();
            let stop = Arc::clone(&cancel);
            let id = request.id.clone();
            cx.spawn(async move |this, cx| {
                let doc = cx
                    .background_executor()
                    .spawn(async move { crate::diff::compute(&job, &stop).ok() })
                    .await;
                let _ = this.update(cx, |this, cx| this.diff_ready(&id, doc, cx));
            })
        });
        Some(EditDiff {
            request: request.id.clone(),
            input,
            doc: None,
            cancel,
            _task: task,
        })
    }

    /// The diff computed in the background arrived.
    fn diff_ready(&mut self, request: &RequestId, doc: Option<DiffDoc>, cx: &mut Context<Self>) {
        let Some(diff) = self.diff.as_mut().filter(|diff| &diff.request == request) else {
            return;
        };
        diff.doc = doc;
        self.rebuild_lines();
        cx.notify();
    }

    /// The viewer's lines from what is known of the shown request.
    fn rebuild_lines(&mut self) {
        let Some((id, what)) = &self.subject else {
            self.lines = None;
            self.masked = 0;
            return;
        };
        let edit = self
            .diff
            .as_ref()
            .filter(|diff| &diff.request == id)
            .map(|diff| match &diff.doc {
                Some(doc) => Edit::Diff(doc),
                None => Edit::Sides(&diff.input),
            });
        let (lines, masked) =
            crate::requests::shown::mask_lines_counted(input_lines(what, edit), &self.masker);
        self.masked = masked;
        self.lines = Some((id.clone(), Arc::new(lines)));
        self.rows = None;
    }

    /// Columns of the code face the viewer holds: from its width as last
    /// laid out (until then, the card's widest or the window's width).
    fn viewer_columns(&self, window: &Window, _t: &NavakTokens) -> usize {
        let rem = window.rem_size();
        // The size the viewer draws its text at.
        let size = px_f(INPUT_TEXT_PX).to_pixels(rem);
        let system = window.text_system();
        let font = system.resolve_font(&gpui_kit::font(mono_font()));
        let advance = system
            .advance(font, size, 'M')
            .map_or(f32::from(size) * 0.6, |advance| f32::from(advance.width));
        let width = self.viewer_width.unwrap_or_else(|| {
            f32::from(px_rems(CARD_MAX_PX).to_pixels(rem))
                .min(f32::from(window.viewport_size().width))
        });
        columns_for(
            width - 2.0 * f32::from(px_rems(INPUT_ROW_INSET_PX).to_pixels(rem)),
            advance,
        )
    }

    /// Cuts the viewer's lines to `columns` when they are not already.
    fn ensure_rows(&mut self, columns: usize) {
        let Some((id, lines)) = &self.lines else {
            self.rows = None;
            return;
        };
        if self
            .rows
            .as_ref()
            .is_some_and(|(rows_id, at, _)| rows_id == id && *at == columns)
        {
            return;
        }
        self.rows = Some((id.clone(), columns, Arc::new(wrap(lines, columns))));
    }

    fn question_card(
        &mut self,
        request: &PendingRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> QuestionCard {
        let asked = questions(request);
        let s = &self.strings.requests;
        let items: Vec<QuestionnaireItemDefinition> = asked
            .iter()
            .enumerate()
            .map(|(index, question)| {
                let other =
                    cx.new(|cx| InputState::new(window, cx).placeholder(s.other_placeholder));
                QuestionnaireItemDefinition::new(item_name(index), question.text.clone())
                    .with_required(true)
                    .with_multiple(question.multiple)
                    .with_choices(question.options.iter().enumerate().map(|(n, option)| {
                        let choice = QuestionnaireChoiceDefinition::new(
                            choice_name(n),
                            option.label.clone(),
                        );
                        match &option.description {
                            Some(description) => choice.with_description(description.clone()),
                            None => choice,
                        }
                    }))
                    .with_input(QuestionnaireInputDefinition::new(other, s.other))
            })
            .collect();
        let mut state = None;
        let mut subscription = None;
        if !asked.is_empty() {
            // Names and values are made unique above, so the schema holds;
            // a refusal still only costs the widget, never the request.
            let mut refused = false;
            let entity = cx.new(|cx| match QuestionnaireState::new(items, cx) {
                Ok(state) => state.with_shortcuts(QuestionnaireShortcutMode::Numbers),
                Err(error) => {
                    tracing::warn!(%error, "the questions do not make a questionnaire");
                    refused = true;
                    empty_questionnaire(cx)
                }
            });
            if !refused {
                subscription = Some(cx.subscribe_in(&entity, window, Self::on_questionnaire));
                state = Some(entity);
            }
        }
        QuestionCard {
            request: request.id.clone(),
            questions: asked,
            state,
            _subscription: subscription,
        }
    }

    fn on_questionnaire(
        &mut self,
        _: &Entity<QuestionnaireState>,
        event: &QuestionnaireEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let QuestionnaireEvent::Submit(submission) = event {
            self.submit_questions(submission, window, cx);
        }
    }

    fn submit_questions(
        &mut self,
        submission: &QuestionnaireSubmission,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(card) = &self.question else {
            return;
        };
        let picked: Vec<Picked> = (0..card.questions.len())
            .map(|index| {
                let answer = submission.answer(&item_name(index));
                Picked {
                    options: answer
                        .map(|answer| {
                            answer
                                .choices()
                                .iter()
                                .filter_map(|value| choice_index(value))
                                .collect()
                        })
                        .unwrap_or_default(),
                    other: answer
                        .and_then(QuestionnaireAnswer::freeform)
                        .map(ToString::to_string),
                }
            })
            .collect();
        let request = card.request.clone();
        if let Some(answer) = question_answer(&card.questions, &picked) {
            self.send(&request, answer, None, false, window, cx);
        }
    }

    /// Answers the shown permission request, if the guard lets the press
    /// through and the request offers `choice`. Returns whether it went.
    pub fn answer_permission(
        &mut self,
        choice: &PermissionChoice,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(request) = self.shown_request().cloned() else {
            return false;
        };
        if request.kind == RequestKind::Question {
            return false;
        }
        let choice = match choice {
            PermissionChoice::Deny(text) if text.is_empty() => {
                PermissionChoice::Deny(self.reason.read(cx).value().to_string())
            }
            other => other.clone(),
        };
        let Some(answer) = permission_answer(&request, &choice, self.blocked()) else {
            return false;
        };
        self.send(&request.id, answer, None, held, window, cx)
    }

    /// What "remember" would cover on the shown request, when the card
    /// offers it: only while the engine keeps rules and the card has read
    /// what the request is about.
    fn remember_reach(&self) -> Option<Reach> {
        if !self.rules_supported {
            return None;
        }
        let request = self.shown_request()?;
        let (_, what) = self.subject.as_ref().filter(|(id, _)| id == &request.id)?;
        remember_reach(request, what)
    }

    /// Answers the shown permission request and keeps a rule for calls like
    /// it, if the guard lets the press through and the card offers it.
    /// Returns whether it went.
    pub fn answer_remembering(
        &mut self,
        choice: RememberChoice,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.rules_supported {
            return false;
        }
        let Some(request) = self.shown_request().cloned() else {
            return false;
        };
        let Some((_, what)) = self.subject.as_ref().filter(|(id, _)| id == &request.id) else {
            return false;
        };
        let reason = self.reason.read(cx).value().to_string();
        let Some(answer) = remember_answer(&request, what, choice, &reason, self.blocked()) else {
            return false;
        };
        self.send(&request.id, answer, Some(choice), held, window, cx)
    }

    /// Answers the shown request with what the questions widget holds.
    pub fn submit_question(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.questionnaire().cloned() else {
            return false;
        };
        if !self.guard_allows(false) {
            return false;
        }
        state.update(cx, |state, cx| state.submit(window, cx))
    }

    fn shown_request(&self) -> Option<&PendingRequest> {
        let session = self.session.as_ref()?;
        let entry = self.model.current(session)?;
        (Some(&entry.request.id) == self.shown.as_ref()).then_some(&entry.request)
    }

    fn guard_allows(&mut self, held: bool) -> bool {
        let allowed = self
            .shown
            .as_ref()
            .is_some_and(|id| self.guard.allows(id, self.now(), held));
        if !allowed {
            self.turned_away += 1;
        }
        allowed
    }

    /// Sends `answer` to `request` of the open session: only through the
    /// guard, and only if the model takes it for the request shown.
    fn send(
        &mut self,
        request: &RequestId,
        answer: RequestAnswer,
        remember: Option<RememberChoice>,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(session) = self.session.clone() else {
            return false;
        };
        if self.shown.as_ref() != Some(request) || !self.guard_allows(held) {
            return false;
        }
        let ticket = match self.model.begin(&session, request) {
            Ok(ticket) => ticket,
            Err(refusal) => {
                tracing::info!(%refusal, "an answer was not sent");
                return false;
            }
        };
        if remember.is_some() {
            self.model.mark_remembering(ticket);
        }
        self.next_request += 1;
        let id = ActionId(ANSWER_REQUESTS + self.next_request);
        self.tickets.insert(id, ticket);
        cx.emit(RequestsRequest(ActionRequest {
            request: id,
            session,
            action: SessionAction::Answer(Box::new(Answer {
                request: request.clone(),
                answer,
                remember: remember.map(RememberChoice::scope),
            })),
        }));
        self.sync(window, cx);
        true
    }

    /// Whether the reason field has focus.
    fn in_reason(&self, window: &Window, cx: &App) -> bool {
        self.reason.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Where focus is inside the card.
    fn focus_at(&self, window: &Window, cx: &App) -> Focus {
        if self.in_reason(window, cx) {
            return Focus::ReasonField;
        }
        self.buttons
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
            .map_or(Focus::Card, |(action, _)| Focus::Button(*action))
    }

    fn button_focus(&self, action: CardAction) -> Option<&FocusHandle> {
        self.buttons
            .iter()
            .find(|(each, _)| *each == action)
            .map(|(_, handle)| handle)
    }

    /// A button's click: it counts only when its press went down on this
    /// showing of the request the card shows now.
    fn click(&mut self, action: CardAction, window: &mut Window, cx: &mut Context<Self>) {
        let pressed = self
            .shown
            .clone()
            .is_some_and(|id| self.guard.click(&id, self.now()));
        if !pressed {
            self.turned_away += 1;
            return;
        }
        self.run(action, false, window, cx);
    }

    /// Keys on the card, before anything inside it sees them: the table's
    /// actions, and nothing at all while the guard holds the card back.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = keystroke_text(event);
        let question = self.question.is_some();
        let focus = self.focus_at(window, cx);
        if keys == "escape" {
            cx.stop_propagation();
            window.focus(&self.focus_handle, cx);
            cx.emit(RequestsLeave);
            return;
        }
        if question {
            // The questions widget takes its own keys, but not before the
            // card is armed and never from a held key.
            let allowed = self
                .shown
                .as_ref()
                .is_some_and(|id| self.guard.allows(id, self.now(), event.is_held));
            if !allowed && !is_editing_key(&keys) {
                self.turned_away += 1;
                cx.stop_propagation();
            }
            return;
        }
        // The card answers only from its own focus. The key reaches this
        // handler only along the focus path through the card, and the gate
        // is spelled out here too, so no other path can make `Enter` in the
        // message field an answer.
        let inside = self.focus_handle.contains_focused(window, cx);
        let Some(action) = card_key(&keys, inside.then_some(focus)) else {
            self.confirm.reset();
            return;
        };
        cx.stop_propagation();
        window.prevent_default();
        if action.is_lasting() {
            // A held key never answers, and never counts as the second press.
            let now = self.now();
            let ready = self
                .shown
                .as_ref()
                .is_some_and(|id| self.guard.allows(id, now, event.is_held));
            if !ready {
                self.turned_away += 1;
                return;
            }
            if self.confirm.press(action, &keys, now) == Press::Armed {
                self.schedule_confirm_end(cx);
                cx.notify();
                return;
            }
        } else {
            self.confirm.reset();
        }
        self.run(action, event.is_held, window, cx);
    }

    /// Redraws the card when the first press of a lasting answer runs out,
    /// so its mark goes away.
    fn schedule_confirm_end(&mut self, cx: &mut Context<Self>) {
        let Some(end) = self.confirm.expires_at() else {
            return;
        };
        let wait = end.saturating_duration_since(self.now()) + Duration::from_millis(10);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Runs a card action, as its key or button would.
    pub fn run(
        &mut self,
        action: CardAction,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let first_rule = self
            .shown_request()
            .and_then(|request| remember_options(request).first().map(|option| option.index));
        match action {
            CardAction::AllowOnce => {
                self.answer_permission(&PermissionChoice::AllowOnce, held, window, cx)
            }
            CardAction::AllowSession => {
                self.answer_permission(&PermissionChoice::AllowSession, held, window, cx)
            }
            CardAction::AllowAlways => match first_rule {
                Some(index) => {
                    self.answer_permission(&PermissionChoice::AllowAlways(index), held, window, cx)
                }
                None => false,
            },
            CardAction::Deny => {
                self.answer_permission(&PermissionChoice::Deny(String::new()), held, window, cx)
            }
            CardAction::Cancel => {
                self.answer_permission(&PermissionChoice::Cancel, held, window, cx)
            }
            CardAction::WriteReason => {
                let handle = self.reason.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
                true
            }
            CardAction::Leave => {
                cx.emit(RequestsLeave);
                true
            }
            CardAction::RememberAllowSession
            | CardAction::RememberAllowProject
            | CardAction::RememberDenySession
            | CardAction::RememberDenyProject => match action.remember() {
                Some(choice) => self.answer_remembering(choice, held, window, cx),
                None => false,
            },
        }
    }

    fn on_reason(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `Enter` in the reason field refuses (the table's row for it); it
        // never allows.
        if let InputEvent::PressEnter { .. } = event
            && action_for("enter", Scope::ReasonField) == Some(CardAction::Deny)
        {
            self.run(CardAction::Deny, false, window, cx);
        }
    }

    fn on_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        cx.emit(RequestsLeave);
    }
}

/// The read of `request`'s input as the card sees it: `None` when the input
/// came with the request, else where its read stands (`None` inside: not
/// asked yet).
fn left_out_or_read(
    request: &PendingRequest,
    fetch: Option<InputFetch>,
) -> Option<Option<InputFetch>> {
    (left_out(request) || fetch == Some(InputFetch::Loaded)).then_some(fetch)
}

fn empty_questionnaire(cx: &mut Context<QuestionnaireState>) -> QuestionnaireState {
    match QuestionnaireState::new(Vec::new(), cx) {
        Ok(state) => state,
        // An empty schema has nothing to repeat or contradict.
        Err(_) => unreachable!("an empty questionnaire is always valid"),
    }
}

fn item_name(index: usize) -> String {
    format!("q{index}")
}

fn choice_name(index: usize) -> String {
    format!("o{index}")
}

fn choice_index(value: &str) -> Option<usize> {
    value.strip_prefix('o')?.parse().ok()
}

/// Keys that only move or edit inside the questions widget: they may pass
/// while the card is not armed, since they decide nothing.
fn is_editing_key(keys: &str) -> bool {
    matches!(keys, "up" | "down" | "left" | "right" | "tab" | "shift-tab")
}

/// A keystroke as the key table writes it: `ctrl-alt-enter`, `y`.
fn keystroke_text(event: &KeyDownEvent) -> String {
    let keystroke = &event.keystroke;
    let modifiers = keystroke.modifiers;
    let mut text = String::new();
    for (on, name) in [
        (modifiers.control, "ctrl-"),
        (modifiers.alt, "alt-"),
        (modifiers.shift, "shift-"),
        (modifiers.platform, "win-"),
    ] {
        if on {
            text.push_str(name);
        }
    }
    text.push_str(&keystroke.key);
    text
}

/// `m:ss` since `opened_at` (Unix ms).
pub fn waiting_text(opened_at: i64, now_ms: i64) -> String {
    let seconds = (now_ms - opened_at).max(0) / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

/// A key cap on a button: quiet on a plain button, light on the blue one.
fn cap(ink: &Ink, label: String, on_blue: bool) -> Div {
    div()
        .flex_none()
        .h(px_rems(17))
        .px(px_rems(5))
        .rounded(px_rems(4))
        .border_1()
        .border_color(if on_blue {
            ink.on_blue.alpha(0.4)
        } else {
            ink.line_strong
        })
        .text_size(px_f(10.5))
        .line_height(px_rems(15))
        .font_weight(gpui_kit::FontWeight::NORMAL)
        .text_color(if on_blue {
            ink.on_blue.alpha(0.85)
        } else {
            ink.muted
        })
        .child(label)
}

/// How a button of the card looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// The default answer: blue, ringed.
    Primary,
    /// The other answers on the card's face: framed.
    Secondary,
    /// The rest: words only, filled under the pointer.
    Quiet,
}

/// The caps of a card action: its digit, else its first key; the default
/// answer shows `Enter` as well.
fn caps_of(action: CardAction, primary: bool) -> Vec<String> {
    let mut caps: Vec<String> = digit_for(action)
        .or_else(|| keys_for(action))
        .map(key_label)
        .into_iter()
        .collect();
    if primary && keys_for(action) == Some("enter") {
        caps.push(key_label("enter"));
    }
    caps
}

/// How a key of the table reads on screen.
fn key_label(keys: &str) -> String {
    keys.split('-')
        .map(|part| match part {
            "enter" => "Enter".to_owned(),
            "escape" => "Esc".to_owned(),
            "ctrl" => "Ctrl".to_owned(),
            "alt" => "Alt".to_owned(),
            "shift" => "Shift".to_owned(),
            other => other.to_uppercase(),
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// A labelled block whose text is shown whole, wrapped, in the code face;
/// a tall one scrolls inside the card. `id` names the block among the
/// card's (its scroll position is kept by it). The caller passes text that
/// went through [`visible`].
fn whole_text(
    t: &NavakTokens,
    id: (&'static str, u64),
    label: SharedString,
    text: String,
) -> impl IntoElement {
    let ink = Ink::of(t);
    v_flex()
        .gap(px_rems(4))
        .child(
            div()
                .text_size(px_rems(12))
                .text_color(ink.muted)
                .child(label),
        )
        .child(
            div()
                .id(id)
                .w_full()
                .max_h(px_rems(BLOCK_MAX_PX))
                .overflow_y_scroll()
                .px(px_rems(12))
                .py(px_rems(7))
                .rounded(px_rems(9))
                .border_1()
                .border_color(ink.line_strong)
                .bg(ink.canvas)
                .font_family(mono_font())
                .text_size(px_f(12.5))
                .line_height(px_rems(19))
                .text_color(ink.text)
                .child(text),
        )
}

/// One line of the input viewer, one code line high.
fn input_row(
    t: &NavakTokens,
    s: &'static strings::RequestStrings,
    line: &ShownLine,
    line_h: gpui_kit::Rems,
) -> AnyElement {
    let ink = Ink::of(t);
    let row = h_flex()
        .h(line_h)
        .px(px_rems(INPUT_ROW_INSET_PX))
        .gap(t.space.sm)
        .whitespace_nowrap();
    let (bg, ink, text) = match line {
        ShownLine::Heading(heading) => {
            let label: SharedString = match heading {
                Heading::Command => s.command.into(),
                Heading::Path => s.path.into(),
                Heading::Url => s.url.into(),
                Heading::Pattern => s.pattern.into(),
                Heading::Plan => s.plan.into(),
                Heading::Field(name) => field_label(s, name),
                Heading::Input => s.input.into(),
                Heading::Diff => s.edit.into(),
                Heading::Before(n) => s.before.replace("{n}", &(n + 1).to_string()).into(),
                Heading::After(n) => s.after.replace("{n}", &(n + 1).to_string()).into(),
            };
            return row
                .font_family(crate::theme::ui_font())
                .text_size(px_rems(12))
                .text_color(ink.muted)
                .child(label)
                .into_any_element();
        }
        ShownLine::Gap => {
            return row
                .child(div().w_full().border_t_1().border_color(ink.line))
                .into_any_element();
        }
        ShownLine::Text(text) => (None, ink.text, text),
        ShownLine::Added(text) => (Some(t.diff.added), t.diff.added_text, text),
        ShownLine::Removed(text) => (Some(t.diff.removed), t.diff.removed_text, text),
        ShownLine::Context(text) => (None, ink.text2, text),
    };
    row.when_some(bg, |row, bg| row.bg(bg))
        .text_color(ink)
        .child(SharedString::from(text.clone()))
        .into_any_element()
}

/// The label of an input field: a translated one for the fields Claude
/// Code's tools use, the field's own name otherwise.
fn field_label(s: &'static strings::RequestStrings, name: &str) -> SharedString {
    match name {
        "command" | "cmd" => s.command.into(),
        "description" => s.field_description.into(),
        "file_path" | "notebook_path" | "path" => s.path.into(),
        "url" => s.url.into(),
        "pattern" | "query" => s.pattern.into(),
        "content" => s.field_content.into(),
        "old_string" => s.field_old.into(),
        "new_string" => s.field_new.into(),
        other => SharedString::from(other.to_owned()),
    }
}

/// A labelled list of rules, one block each: where one rule ends never
/// depends on what a rule holds. The rules went through [`visible`].
fn rule_block(t: &NavakTokens, label: SharedString, rules: &[String]) -> impl IntoElement {
    let ink = Ink::of(t);
    // One quiet line: what the choice keeps, then the rules themselves,
    // each whole (they wrap, never clip).
    h_flex()
        .flex_wrap()
        .items_center()
        .gap_x(px_rems(6))
        .child(
            div()
                .text_size(px_rems(12))
                .text_color(ink.muted)
                .child(label),
        )
        .children(rules.iter().map(|rule| {
            div()
                .max_w_full()
                .font_family(mono_font())
                .text_size(px_rems(12))
                .line_height(px_rems(18))
                .text_color(ink.text2)
                .child(rule.clone())
        }))
}

fn place_text(strings: &strings::RequestStrings, destination: Destination) -> &'static str {
    match destination {
        Destination::Local => strings.place_local,
        Destination::Project => strings.place_project,
        Destination::User => strings.place_user,
    }
}

impl RequestsView {
    /// What the second press of a lasting answer would keep, in words.
    fn confirm_text(&self, action: CardAction, request: &PendingRequest) -> String {
        let s = &self.strings.requests;
        let key = caps_of(action, false).join("+");
        let rule = match action {
            CardAction::AllowAlways => remember_options(request)
                .first()
                .map(|first| {
                    format!(
                        "{} ({})",
                        first.rules.join(", "),
                        place_text(s, first.destination)
                    )
                })
                .unwrap_or_default(),
            _ => {
                let label = match action {
                    CardAction::RememberAllowSession => s.remember_allow_session,
                    CardAction::RememberAllowProject => s.remember_allow_project,
                    CardAction::RememberDenySession => s.remember_deny_session,
                    _ => s.remember_deny_project,
                };
                let covers = match self.remember_reach() {
                    Some(Reach::Command) => s.remember_command.to_owned(),
                    Some(Reach::File(path)) => s.remember_file.replace("{path}", &path),
                    Some(Reach::Mcp(tool)) => s.remember_mcp.replace("{tool}", &tool),
                    None => String::new(),
                };
                format!("{label}: {covers}")
            }
        };
        s.confirm_again
            .replace("{key}", &key)
            .replace("{rule}", &rule)
    }

    fn notice_text(&self, notice: Notice) -> String {
        let s = &self.strings.requests;
        match notice {
            Notice::WithdrawnByAgent => s.withdrawn.to_owned(),
            Notice::TurnStopped => s.turn_stopped.to_owned(),
            Notice::ProcessEnded => s.process_ended.to_owned(),
            Notice::AnsweredElsewhere => s.answered_elsewhere.to_owned(),
            Notice::Unsure => s.unsure.to_owned(),
            Notice::RememberRefused => s.remember_refused.to_owned(),
            Notice::Refused(error) => {
                let reason = match error {
                    ActionError::Busy => self.strings.reason_busy,
                    ActionError::NotFound => self.strings.reason_not_found,
                    ActionError::Rejected => self.strings.reason_rejected,
                    ActionError::Unavailable => self.strings.reason_unavailable,
                    ActionError::Failed
                    | ActionError::Unknown
                    | ActionError::TooLarge
                    | ActionError::Lost
                    | ActionError::IdTaken
                    | ActionError::PickUnsupported
                    | ActionError::PickExpired => self.strings.reason_failed,
                };
                s.refused.replace("{reason}", reason)
            }
        }
    }

    fn permission_body(
        &self,
        request: &PendingRequest,
        (answering, armed): (bool, bool),
        (focused, reason_open): (Option<CardAction>, bool),
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = *cx.tokens();
        let s = &self.strings.requests;
        let blocked = self.blocked();
        let mut parts: Vec<AnyElement> = Vec::new();
        if let Some(viewer) = self.input_viewer(&t, request, cx) {
            parts.push(viewer);
        }
        if let Some(incomplete) = blocked {
            let size = format!("{} KB", request.input_bytes.div_ceil(1024));
            let why = match incomplete {
                Incomplete::LeftOut => {
                    let text = match self.model.input_fetch(&request.id) {
                        None | Some(InputFetch::Loading(_)) => s.input_loading,
                        Some(InputFetch::Failed(failure)) => match failure {
                            InputFailure::TooLarge => s.input_over_limit,
                            InputFailure::OldEngine => s.input_old_engine,
                            InputFailure::NoLink => s.input_no_link,
                            InputFailure::Closed => s.input_closed,
                            InputFailure::Failed => s.input_failed,
                        },
                        // Loaded yet still left out: an engine that sent a
                        // `null` input; nothing is shown to allow.
                        Some(InputFetch::Loaded) => s.input_left_out,
                    };
                    text.replace("{size}", &size)
                }
                Incomplete::TooLong => s.input_too_long.to_owned(),
            };
            parts.push(
                div()
                    .text_size(px_rems(12))
                    .text_color(Ink::of(&t).amber)
                    .child(why)
                    .into_any_element(),
            );
        }
        if let Some(reason) = &request.decision_reason {
            parts.push(
                whole_text(
                    &t,
                    ("request-reason", 0),
                    s.reason.into(),
                    visible(reason, Lines::Keep),
                )
                .into_any_element(),
            );
        }
        let session = session_rule(request).filter(|_| blocked.is_none());
        if let Some(rules) = &session {
            parts.push(rule_block(&t, s.session_rule.into(), rules).into_any_element());
        }
        let remember = if blocked.is_none() {
            remember_options(request)
        } else {
            Vec::new()
        };
        if let Some(first) = remember.first() {
            let label = s
                .always_rule
                .replace("{place}", place_text(s, first.destination));
            parts.push(rule_block(&t, label.into(), &first.rules).into_any_element());
        }
        let reach = self.remember_reach();
        let remember_allow = reach.is_some() && blocked.is_none();
        let disabled = answering || !armed;
        let plan = request.kind == RequestKind::Plan;
        let ink = Ink::of(&t);
        // The three answers on the card's face, by their keys: refuse,
        // allow once (the default), allow for this session.
        let mut face = h_flex()
            .flex_wrap()
            .gap(px_rems(10))
            .pt(px_rems(2))
            .items_center();
        face = face.child(self.answer_button(
            &ink,
            "request-deny",
            s.deny,
            CardAction::Deny,
            Look::Secondary,
            disabled,
            focused,
            cx,
        ));
        if blocked.is_none() {
            face = face.child(self.answer_button(
                &ink,
                "request-allow",
                if plan { s.approve } else { s.allow },
                CardAction::AllowOnce,
                Look::Primary,
                disabled,
                focused,
                cx,
            ));
        }
        if session.is_some() {
            face = face.child(self.answer_button(
                &ink,
                "request-session",
                s.allow_session,
                CardAction::AllowSession,
                Look::Secondary,
                disabled,
                focused,
                cx,
            ));
        }
        parts.push(face.into_any_element());
        // The rest, quieter, on a row of their own under the three: always
        // allow, refuse with a reason (until its field opens: `M` or this
        // button), stop the turn.
        let mut rest = h_flex()
            .flex_wrap()
            .gap(px_rems(2))
            .ml(px_f(-8.))
            .items_center();
        if !remember.is_empty() {
            rest = rest.child(self.answer_button(
                &ink,
                "request-always",
                s.allow_always,
                CardAction::AllowAlways,
                Look::Quiet,
                disabled,
                focused,
                cx,
            ));
        }
        if !reason_open {
            rest = rest.child(self.answer_button(
                &ink,
                "request-reason",
                s.reason_button,
                CardAction::WriteReason,
                Look::Quiet,
                answering,
                focused,
                cx,
            ));
        }
        rest = rest.child(self.answer_button(
            &ink,
            "request-cancel",
            s.cancel,
            CardAction::Cancel,
            Look::Quiet,
            disabled,
            focused,
            cx,
        ));
        parts.push(rest.into_any_element());
        if let Some(reach) = &reach {
            let covers = match reach {
                Reach::Command => s.remember_command.to_owned(),
                Reach::File(path) => s.remember_file.replace("{path}", path),
                Reach::Mcp(tool) => s.remember_mcp.replace("{tool}", tool),
            };
            let mut remember = h_flex().flex_wrap().gap(px_rems(6)).items_center();
            if remember_allow {
                remember = remember
                    .child(self.answer_button(
                        &ink,
                        "request-remember-allow-session",
                        s.remember_allow_session,
                        CardAction::RememberAllowSession,
                        Look::Quiet,
                        disabled,
                        focused,
                        cx,
                    ))
                    .child(self.answer_button(
                        &ink,
                        "request-remember-allow-project",
                        s.remember_allow_project,
                        CardAction::RememberAllowProject,
                        Look::Quiet,
                        disabled,
                        focused,
                        cx,
                    ));
            }
            remember = remember
                .child(self.answer_button(
                    &ink,
                    "request-remember-deny-session",
                    s.remember_deny_session,
                    CardAction::RememberDenySession,
                    Look::Quiet,
                    disabled,
                    focused,
                    cx,
                ))
                .child(self.answer_button(
                    &ink,
                    "request-remember-deny-project",
                    s.remember_deny_project,
                    CardAction::RememberDenyProject,
                    Look::Quiet,
                    disabled,
                    focused,
                    cx,
                ));
            parts.push(
                v_flex()
                    .id("request-remember")
                    .gap(px_rems(4))
                    .pt(px_rems(10))
                    .border_t_1()
                    .border_color(ink.amber_frame().alpha(0.35))
                    .child(
                        div()
                            .text_size(px_rems(12))
                            .text_color(ink.text2)
                            .child(s.remember_title.replace("{covers}", &covers)),
                    )
                    .child(
                        div()
                            .text_size(px_rems(12))
                            .text_color(ink.muted)
                            .child(s.remember_note),
                    )
                    .child(remember)
                    .into_any_element(),
            );
        }
        if reason_open {
            parts.push(
                Input::new(&self.reason)
                    .small()
                    .disabled(answering)
                    .into_any_element(),
            );
        }
        parts
    }

    /// One answer of the card as a button with its keys on it. A click
    /// counts only on this showing of the request; `Enter` or `Space` on
    /// it, once focused, presses it (the card's key handler does that).
    #[allow(clippy::too_many_arguments)]
    fn answer_button(
        &self,
        ink: &Ink,
        id: &'static str,
        label: &'static str,
        action: CardAction,
        look: Look,
        disabled: bool,
        focused: Option<CardAction>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let primary = look == Look::Primary;
        let has_focus = focused == Some(action);
        let view = cx.entity();
        let mut button = h_flex()
            .id((id, self.guard.generation()))
            .flex_none()
            .h(px_rems(32))
            .px(px_rems(12))
            .gap(px_rems(8))
            .items_center()
            .rounded(px_rems(9))
            .text_size(px_rems(13))
            .font_weight(crate::theme::fonts::EMPHASIS)
            .tab_index(0)
            .tab_stop(!disabled);
        button = match look {
            Look::Primary => {
                button
                    .bg(ink.blue)
                    .text_color(ink.on_blue)
                    .shadow(vec![gpui_kit::BoxShadow {
                        color: if has_focus { ink.blue } else { ink.blue_ring() },
                        offset: gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
                        blur_radius: gpui_kit::px(0.),
                        spread_radius: gpui_kit::px(3.),
                        inset: false,
                    }])
            }
            Look::Secondary => button
                .border_1()
                .border_color(if has_focus {
                    ink.text2
                } else {
                    ink.line_strong
                })
                .bg(ink.canvas)
                .text_color(ink.text)
                .when(!disabled, |b| b.hover(|b| b.bg(ink.raised))),
            Look::Quiet => button
                .h(px_rems(28))
                .px(px_rems(8))
                .border_1()
                .border_color(if has_focus {
                    ink.text2
                } else {
                    ink.text.alpha(0.)
                })
                .font_weight(gpui_kit::FontWeight::NORMAL)
                .text_size(px_f(12.5))
                .text_color(ink.text2)
                .when(!disabled, |b| {
                    b.hover(|b| b.bg(ink.raised).text_color(ink.text))
                }),
        };
        if let Some(handle) = self.button_focus(action) {
            button = button.track_focus(handle);
        }
        if self.confirm.armed(self.now()) == Some(action) {
            button = button
                .border_1()
                .border_color(ink.amber)
                .text_color(ink.amber);
        }
        // A click answers; it does not leave focus on the button, where the
        // next key typed would land.
        let button = button.on_any_mouse_down(|_, window, _| window.prevent_default());
        let button = button.child(label).children(
            caps_of(action, primary)
                .into_iter()
                .map(|label| cap(ink, label, primary)),
        );
        if disabled {
            button.opacity(0.45).into_any_element()
        } else {
            button
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| this.click(action, window, cx));
                })
                .into_any_element()
        }
    }

    /// The whole input in a viewer of bounded height that draws only the
    /// rows in view, under a line that says how much there is. Rows are cut
    /// to the viewer's width, which is measured as it is laid out: a new
    /// width cuts them again on the next frame.
    fn input_viewer(
        &self,
        t: &NavakTokens,
        request: &PendingRequest,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (_, lines) = self.lines.as_ref().filter(|(id, _)| id == &request.id)?;
        let (_, _, rows) = self.rows.as_ref().filter(|(id, _, _)| id == &request.id)?;
        let total = rows.len();
        if total == 0 {
            return None;
        }
        let s: &'static strings::RequestStrings = &self.strings.requests;
        let size = format!("{} KB", request.input_bytes.div_ceil(1024));
        let summary = s
            .input_size
            .replace("{lines}", &lines.text_lines.to_string())
            .replace("{size}", &size);
        let line_h = t.font.code.line_height;
        let tokens = *t;
        let shown = Arc::clone(rows);
        let list = uniform_list(
            ("request-input", self.guard.generation()),
            total,
            move |range: Range<usize>, _, _| {
                range
                    .filter_map(|index| shown.get(index))
                    .map(|line| input_row(&tokens, s, line, line_h))
                    .collect::<Vec<_>>()
            },
        )
        .h(rems(line_h.0 * total.min(VIEW_LINES) as f32))
        .w_full();
        let view = cx.entity().downgrade();
        let measure = canvas(
            move |bounds, _, cx| {
                let width = f32::from(bounds.size.width);
                if let Some(view) = view.upgrade() {
                    view.update(cx, |this, cx| {
                        if this
                            .viewer_width
                            .is_none_or(|known| (known - width).abs() > 0.5)
                        {
                            this.viewer_width = Some(width);
                            cx.notify();
                        }
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let ink = Ink::of(t);
        // The size line only where the viewer scrolls: a short input is all
        // in view.
        let scrolls = total > VIEW_LINES;
        Some(
            v_flex()
                .gap(px_rems(4))
                .when(scrolls, |viewer| {
                    viewer.child(
                        div()
                            .text_size(px_rems(12))
                            .tabular_figures()
                            .text_color(ink.muted)
                            .child(summary),
                    )
                })
                .child(
                    h_flex()
                        .id("request-command")
                        .w_full()
                        .items_start()
                        .py(px_rems(7))
                        .pl(px_rems(12))
                        .rounded(px_rems(9))
                        .border_1()
                        .border_color(ink.line_strong)
                        .bg(ink.canvas)
                        .child(
                            div().flex_none().h(line_h).flex().items_center().child(
                                Icon::new(IconName::SquareTerminal)
                                    .size(px_rems(14))
                                    .text_color(ink.muted),
                            ),
                        )
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .font_family(mono_font())
                                .text_size(px_f(INPUT_TEXT_PX))
                                .line_height(line_h)
                                .text_color(ink.text)
                                .child(measure)
                                .child(list),
                        )
                        // Found by tests that click on the command's text.
                        .test_support(),
                )
                .into_any_element(),
        )
    }

    fn question_body(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = *cx.tokens();
        let s = &self.strings.requests;
        let Some(card) = &self.question else {
            return Vec::new();
        };
        let Some(state) = &card.state else {
            return vec![
                div()
                    .text_color(t.attention.text)
                    .child(s.question_broken)
                    .into_any_element(),
            ];
        };
        let items = card.questions.iter().enumerate().map(|(index, question)| {
            let name = item_name(index);
            QuestionnaireItem::new(state, name.clone())
                .child(
                    v_flex()
                        .gap(t.space.xs)
                        .when_some(question.header.clone(), |column, header| {
                            column.child(
                                div()
                                    .text_role(t.font.caption)
                                    .text_color(t.text.secondary)
                                    .child(header),
                            )
                        })
                        .child(
                            div()
                                .text_role(t.font.strong)
                                .text_color(t.text.primary)
                                .child(question.text.clone()),
                        ),
                )
                .child(QuestionnaireChoices::new(state, name.clone()).children(
                    question.options.iter().enumerate().map(|(n, _)| {
                        QuestionnaireChoice::new(state, name.clone(), choice_name(n))
                    }),
                ))
                .child(QuestionnaireInput::new(state, name.clone()))
                .child(QuestionnaireError::new(state, name))
        });
        let ink = Ink::of(&t);
        vec![
            Questionnaire::new(state)
                .small()
                .child(QuestionnaireProgress::new(state))
                .children(items)
                .child(
                    QuestionnaireActions::new(state)
                        .child(QuestionnairePrevious::new(state))
                        .child(QuestionnaireNext::new(state))
                        .child(QuestionnaireSubmit::new(state)),
                )
                .into_any_element(),
            div()
                .text_size(px_rems(12))
                .text_color(ink.muted)
                .child(s.question_keys)
                .into_any_element(),
        ]
    }
}

impl Render for RequestsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.shown.is_some()
            && let Some(probe) = &self.probe
        {
            probe.start(cx.entity(), window);
        }
        let Some(session) = self.session.clone() else {
            return div().into_any_element();
        };
        let Some(entry) = self.model.current(&session).cloned() else {
            // No request: a notice of the last one may still be worth a line.
            let t = *cx.tokens();
            let Some(notice) = self.model.notice(&session) else {
                return div().into_any_element();
            };
            return div()
                .w_full()
                .px(px_rems(crate::feed_view::row::GUTTER_PX))
                .pb(px_rems(8))
                .child(
                    div()
                        .max_w(px_rems(CARD_MAX_PX))
                        .mx_auto()
                        .text_size(px_rems(12))
                        .text_color(Ink::of(&t).text2)
                        .child(self.notice_text(notice)),
                )
                .into_any_element();
        };
        let t = *cx.tokens();
        let s = &self.strings.requests;
        let request = &entry.request;
        if request.kind != RequestKind::Question {
            let columns = self.viewer_columns(window, &t);
            self.ensure_rows(columns);
        }
        if std::mem::take(&mut self.rearm_on_render) {
            self.guard.content_changed(self.now());
            self.schedule_ready(cx);
        }
        let answering = !matches!(entry.state, EntryState::Open);
        let armed = self.armed();
        let focused = self.has_focus(window, cx);
        let ink = Ink::of(&t);
        let focused_button = self
            .buttons
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
            .map(|(action, _)| *action);
        let reason_open = self.in_reason(window, cx) || !self.reason.read(cx).value().is_empty();
        // Focus coming into the card by any way (`F7`, `Tab`, the reason
        // field) holds presses back again, as a new card does; leaving drops
        // a pending second press.
        if focused && !self.had_focus {
            self.guard.reshow(self.now());
            self.schedule_ready(cx);
        }
        if !focused && self.had_focus {
            self.confirm.reset();
        }
        self.had_focus = focused;
        let armed_answer = self.confirm.armed(self.now());
        let tool: String = visible(
            request
                .display_name
                .as_deref()
                .unwrap_or(&request.tool_name),
            Lines::Escape,
        );
        // A name the tool gave itself may say anything: the real one stands
        // beside it whenever the two differ.
        let real_name = (request.kind == RequestKind::Permission
            && request
                .display_name
                .as_deref()
                .is_some_and(|shown| shown != request.tool_name))
        .then(|| visible(&request.tool_name, Lines::Escape));
        // The card asks a question in words: what it would allow.
        let title: SharedString = match request.kind {
            RequestKind::Question => s.question_title.into(),
            RequestKind::Plan => s.plan_question.into(),
            _ => s.permission_question.replace("{tool}", &tool).into(),
        };
        let position = self
            .model
            .position(&session)
            .filter(|(_, total)| *total > 1)
            .map(|(n, total)| {
                s.position
                    .replace("{n}", &n.to_string())
                    .replace("{total}", &total.to_string())
            });
        let waiting = s
            .waiting_since
            .replace("{time}", &clock(request.opened_at, now_ms()));
        let status: Option<SharedString> = if answering {
            Some(s.answering.into())
        } else if self.guard.awaiting_list() {
            Some(s.confirming.into())
        } else if !armed {
            Some(s.arming.into())
        } else if !focused {
            Some(s.to_card.replace("{key}", &key_label(TO_CARD)).into())
        } else {
            None
        };
        let notice = self
            .model
            .notice(&session)
            .map(|notice| self.notice_text(notice));
        let body = match request.kind {
            RequestKind::Question => self.question_body(cx),
            _ => self.permission_body(
                request,
                (answering, armed),
                (focused_button, reason_open),
                cx,
            ),
        };
        let icon = match request.kind {
            RequestKind::Question => IconName::Info,
            _ => IconName::CircleAlert,
        };
        let header = h_flex()
            .min_h(px_rems(22))
            .gap(px_rems(8))
            .items_center()
            .child(Icon::new(icon).size(px_rems(16)).text_color(ink.amber))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px_f(15.5))
                    .line_height(px_rems(22))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(ink.text)
                    .child(title),
            )
            .children(real_name.map(|name| {
                div()
                    .id("request-tool-name")
                    .flex_shrink_0()
                    .max_w(px_rems(240))
                    .truncate()
                    .font_family(mono_font())
                    .text_size(px_rems(12))
                    .text_color(ink.muted)
                    .child(name)
            }))
            .children(position.map(|text| {
                div()
                    .flex_shrink_0()
                    .text_size(px_rems(12))
                    .tabular_figures()
                    .text_color(ink.muted)
                    .child(text)
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px_rems(12))
                    .tabular_figures()
                    .text_color(ink.amber)
                    .child(waiting),
            );
        let description = request
            .description
            .clone()
            .filter(|_| request.kind != RequestKind::Question)
            .map(|text| {
                div()
                    .text_size(px_rems(13))
                    .line_height(px_rems(19))
                    .text_color(ink.text2)
                    .child(visible(&self.masker.mask_owned(text), Lines::Keep))
            });
        let footer = status.map(|text| {
            div()
                .text_size(px_rems(12))
                .text_color(ink.muted)
                .child(text)
        });
        // A new identity for every showing: GPUI keeps a pending press by
        // element, and it must never reach the card that took this one's
        // place.
        let card = v_flex()
            .id(("request-card", self.guard.generation()))
            .key_context(CARD_CONTEXT)
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(Self::on_escape))
            // A click on a card that has just appeared was meant for what
            // was there before it.
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                this.guard.press(this.now());
                if !this.armed() {
                    this.turned_away += 1;
                    cx.stop_propagation();
                }
            }))
            // A press on the card's text or its scrolling does not move focus
            // into it: the next letter typed must still go where it went
            // (the message field), never become an answer. Only `F7`, `Tab`
            // or the reason field take focus there.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .w_full()
            .max_w(px_rems(CARD_MAX_PX))
            .mx_auto()
            .p(px_rems(14))
            .gap(px_rems(10))
            .rounded(px_rems(14))
            .bg(ink.amber_fill())
            .border_1()
            // Focus on the card shows as its frame at full strength: the
            // keys on its buttons work now.
            .border_color(if focused {
                ink.amber
            } else {
                ink.amber_frame()
            })
            .child(header)
            .children(description)
            .children(notice.map(|text| {
                div()
                    .text_size(px_rems(12))
                    .text_color(ink.amber)
                    .child(text)
            }))
            .children(body)
            .children(
                (self.masked > 0 && request.kind != RequestKind::Question).then(|| {
                    div()
                        .id("request-masked")
                        .text_size(px_rems(12))
                        .text_color(ink.muted)
                        .child(self.strings.feed.phrase(self.masked as u64, s.masked_note))
                }),
            )
            .children(armed_answer.map(|action| {
                div()
                    .id("request-confirm")
                    .text_size(px_rems(12))
                    .text_color(ink.amber)
                    .child(self.confirm_text(action, request))
            }))
            .children(footer);
        div()
            .w_full()
            .flex_shrink_0()
            .px(px_rems(crate::feed_view::row::GUTTER_PX))
            .pb(px_rems(crate::feed_view::row::ENTRY_GAP_PX))
            .bg(ink.canvas)
            .child(card)
            .into_any_element()
    }
}

/// `at` (milliseconds) on the local clock: `14:30` today, `06.12 14:30`
/// another day.
fn clock(at: i64, now: i64) -> String {
    thread_local! {
        static ZONE: jiff::tz::TimeZone = jiff::tz::TimeZone::system();
    }
    ZONE.with(|zone| crate::limits::words::clock(at, now, zone))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_time_reads_in_minutes_and_seconds() {
        assert_eq!(waiting_text(0, 21_400), "0:21");
        assert_eq!(waiting_text(0, 3_661_000), "61:01");
        assert_eq!(
            waiting_text(5_000, 0),
            "0:00",
            "a clock behind the engine's"
        );
    }

    #[test]
    fn answers_are_routed_back_by_their_range() {
        assert!(RequestsView::owns(ActionId(ANSWER_REQUESTS + 1)));
        assert!(!RequestsView::owns(ActionId(MESSAGE_REQUESTS + 1)));
        assert!(!RequestsView::owns(ActionId(7)));
    }

    #[test]
    fn keys_read_as_the_table_writes_them() {
        assert_eq!(key_label("enter"), "Enter");
        assert_eq!(key_label("f7"), "F7");
        assert_eq!(key_label("ctrl-enter"), "Ctrl+Enter");
        assert_eq!(choice_index(&choice_name(3)), Some(3));
        assert_eq!(choice_index("x3"), None);
    }

    #[test]
    fn a_row_says_what_its_agent_waits_for() {
        use navak_core::model::{
            AgentKind, Attention, AttentionReason, ProjectId, SessionState, SessionSummary,
        };
        let strings = crate::i18n::Language::Russian.strings();
        let mut summary = SessionSummary {
            provider: None,
            id: SessionId("s".to_owned()),
            agent: AgentKind::Claude,
            project_id: ProjectId(1),
            title: "t".to_owned(),
            state: SessionState::Active,
            attention: None,
            pinned: false,
            archived: false,
            created_at: 1,
            last_activity_at: 1,
            preview: Some("Читаю файл".to_owned()),
        };
        let line = |summary: &SessionSummary| {
            crate::sidebar::row_line(strings, summary, &crate::secrets::Masker::off())
                .map(|line| line.to_string())
        };
        assert_eq!(line(&summary).as_deref(), Some("Читаю файл"));
        for (reason, want) in [
            (AttentionReason::Permission, strings.requests.row_permission),
            (AttentionReason::Question, strings.requests.row_question),
            (AttentionReason::TurnFinished, "Читаю файл"),
        ] {
            summary.attention = Some(Attention { reason, since: 1 });
            assert_eq!(line(&summary).as_deref(), Some(want));
        }
    }
}
