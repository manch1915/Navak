//! The message queue on top of the message field's card: a few compact
//! rows, a line that says the queue is paused, and one while a turn stops.
//!
//! [`QueueView`] draws [`Board`] and turns presses and keys into its
//! operations; what goes to the engine leaves as a [`QueueCommand`] for the
//! window to pass to the bridge, and the answers come back through
//! [`QueueView::on_answer`].
//!
//! Keys (the table is [`KEYS`]): in the message field `Up` in an empty field
//! takes the last waiting card back into it, `Ctrl+Up` moves focus onto the
//! cards, `Ctrl+Shift+Enter` continues a paused queue, `Alt+Enter` switches
//! what `Enter` does during a turn, and `Esc` with nothing left to close stops
//! the turn. On the cards `Up` and `Down` select, `Alt+Up` and `Alt+Down`
//! move, `Enter` edits, `Delete` removes, `Ctrl+Enter` steers, `Esc` (or
//! `Down` past the last card) goes back to the field. Each key of the field
//! that has nothing to do here passes on to the field, so `Up` still moves
//! the caret in a text.

pub mod probe;
mod render;
pub mod strings;

pub use render::{RowNote, field_keys, notice_text, row_note, stage_label};

use gpui_kit::component::input::{Escape, InputEvent, TextareaState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    Subscription, Window,
};
use navak_core::model::{InterruptState, QueueItemId, SessionId, SessionState};
use navak_ipc::Event;

use crate::composer::EnterDuringTurn;
use crate::composer_view::ComposerView;
use crate::engine::{ActionError, QueueReply, QueueRequest, RequestId};
use crate::i18n::Strings;
use crate::queue::{Board, Notice, OpKind, Why};

/// The key context of the cards.
pub const DOCK_CONTEXT: &str = "QueueDock";
/// The key context of the text input of the message field, where the
/// field's queue keys apply.
pub const FIELD_INPUT_CONTEXT: &str = "Composer > Input";
/// Rows a card being edited grows to.
const EDIT_MAX_ROWS: usize = 6;

gpui_kit::actions!(
    queue,
    [
        /// In an empty field: the last waiting card back into it.
        QueueTakeBack,
        /// Focus onto the cards, the last one selected.
        QueueFocus,
        /// The paused queue goes on.
        QueueResume,
        /// What `Enter` does during a turn: queue or steer.
        ToggleEnterDuringTurn,
        /// The card above.
        QueuePrevious,
        /// The card below; past the last, back to the field.
        QueueNext,
        /// The selected card one place up.
        QueueMoveUp,
        /// The selected card one place down.
        QueueMoveDown,
        /// Edit the selected card.
        QueueEdit,
        /// Remove the selected card.
        QueueRemove,
        /// The selected card into the running turn.
        QueueSteer,
        /// Back to the message field.
        QueueBack,
    ]
);

/// Who binds a key of the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The message field's text input.
    Field,
    /// The cards.
    Cards,
}

/// One key of the queue: keystrokes, where, and what it does in words for
/// the hints.
#[derive(Clone, Copy, Debug)]
pub struct KeyEntry {
    /// Keystrokes as GPUI writes them.
    pub keys: &'static str,
    /// Where the binding applies.
    pub place: Place,
}

/// Every key of the queue, in the order of the bindings made from it.
pub const KEYS: &[KeyEntry] = &[
    KeyEntry {
        keys: "up",
        place: Place::Field,
    },
    KeyEntry {
        keys: "ctrl-up",
        place: Place::Field,
    },
    KeyEntry {
        keys: "ctrl-shift-enter",
        place: Place::Field,
    },
    KeyEntry {
        keys: "alt-enter",
        place: Place::Field,
    },
    KeyEntry {
        keys: "up",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "down",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "alt-up",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "alt-down",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "enter",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "f2",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "delete",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "backspace",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "ctrl-enter",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "ctrl-shift-enter",
        place: Place::Cards,
    },
    KeyEntry {
        keys: "escape",
        place: Place::Cards,
    },
];

/// Registers the queue's keys. Call after the text input's own keys are
/// bound (`gpui_kit::init`): a binding made later wins in the same context,
/// so `Up` in the field reaches the queue first and passes on to the
/// caret when the queue has nothing to do with it.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The bindings, from [`KEYS`].
pub fn bindings() -> Vec<KeyBinding> {
    let field = Some(FIELD_INPUT_CONTEXT);
    let cards = Some(DOCK_CONTEXT);
    vec![
        KeyBinding::new(KEYS[0].keys, QueueTakeBack, field),
        KeyBinding::new(KEYS[1].keys, QueueFocus, field),
        KeyBinding::new(KEYS[2].keys, QueueResume, field),
        KeyBinding::new(KEYS[3].keys, ToggleEnterDuringTurn, field),
        KeyBinding::new(KEYS[4].keys, QueuePrevious, cards),
        KeyBinding::new(KEYS[5].keys, QueueNext, cards),
        KeyBinding::new(KEYS[6].keys, QueueMoveUp, cards),
        KeyBinding::new(KEYS[7].keys, QueueMoveDown, cards),
        KeyBinding::new(KEYS[8].keys, QueueEdit, cards),
        KeyBinding::new(KEYS[9].keys, QueueEdit, cards),
        KeyBinding::new(KEYS[10].keys, QueueRemove, cards),
        KeyBinding::new(KEYS[11].keys, QueueRemove, cards),
        KeyBinding::new(KEYS[12].keys, QueueSteer, cards),
        KeyBinding::new(KEYS[13].keys, QueueResume, cards),
        KeyBinding::new(KEYS[14].keys, QueueBack, cards),
    ]
}

/// `Esc` in the message field while a turn runs, with nothing else to
/// close: the window stops the turn.
#[derive(Clone, Copy, Debug)]
pub struct ComposerStop;

impl EventEmitter<ComposerStop> for ComposerView {}

/// An operation for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct QueueCommand(pub QueueRequest);

impl EventEmitter<QueueCommand> for QueueView {}

/// A card being edited.
struct Editing {
    card: QueueItemId,
    /// The card's text when the editor opened.
    original: String,
    input: Entity<TextareaState>,
    _subscription: Subscription,
}

/// The queue over the field. See the module documentation.
pub struct QueueView {
    strings: &'static Strings,
    board: Board,
    composer: Entity<ComposerView>,
    focus_handle: FocusHandle,
    editing: Option<Editing>,
    probe: Option<probe::QueueProbe>,
}

impl Focusable for QueueView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl QueueView {
    /// The queue over `composer`, with no session yet.
    pub fn new(
        strings: &'static Strings,
        composer: Entity<ComposerView>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            strings,
            board: Board::new(),
            composer,
            focus_handle: cx.focus_handle(),
            editing: None,
            probe: None,
        }
    }

    /// Arms the check (`--queue-act=…`); it starts once a session is open.
    pub fn arm(&mut self, probe: Option<probe::QueueProbe>) {
        self.probe = probe;
    }

    /// Moves the request ids up by `base`, before the first: each pane of a
    /// split window has a range of its own (`crate::split::request_base`).
    pub fn set_request_base(&mut self, base: u64) {
        self.board.shift_requests(base);
    }

    /// The model, for checks.
    pub fn board(&self) -> &Board {
        &self.board
    }

    /// The card being edited and its input, for checks.
    pub fn editing(&self) -> Option<(QueueItemId, &Entity<TextareaState>)> {
        self.editing
            .as_ref()
            .map(|editing| (editing.card, &editing.input))
    }

    fn ask(&mut self, request: Option<QueueRequest>, cx: &mut Context<Self>) {
        if let Some(request) = request {
            cx.emit(QueueCommand(request));
        }
        cx.notify();
    }

    // --- From the window -----------------------------------------------------------

    /// Shows the queue of `session` (in `state`) from now on.
    pub fn set_session(
        &mut self,
        session: Option<(SessionId, SessionState)>,
        cx: &mut Context<Self>,
    ) {
        let (id, state) = match session {
            Some((id, state)) => (Some(id), Some(state)),
            None => (None, None),
        };
        if self.board.session() != id.as_ref() {
            self.leave_editor(cx);
        }
        let read = self.board.open(id);
        if let Some(state) = state {
            self.board.set_state(state);
        }
        self.ask(read, cx);
    }

    /// Whose subscription limit would hold the shown session's queue, and
    /// until when.
    pub fn set_limit_hold(
        &mut self,
        hold: Option<crate::limits::LimitHold>,
        cx: &mut Context<Self>,
    ) {
        if self.board.panel_hold() != hold {
            self.board.set_limit_hold(hold);
            cx.notify();
        }
    }

    /// The session shown.
    pub fn session(&self) -> Option<&SessionId> {
        self.board.session()
    }

    /// The state of the shown session changed.
    pub fn set_state(&mut self, state: SessionState, cx: &mut Context<Self>) {
        let turn = self.board.has_turn();
        let stop = self.board.stop_state();
        self.board.set_state(state);
        if turn != self.board.has_turn() || stop != self.board.stop_state() {
            cx.notify();
        }
    }

    /// The link went down or came back.
    pub fn set_link_down(&mut self, down: bool, cx: &mut Context<Self>) {
        let read = self.board.set_link_down(down);
        self.ask(read, cx);
    }

    /// Reconnected: events may have been missed.
    pub fn on_reconnected(&mut self, cx: &mut Context<Self>) {
        let read = self.board.reread();
        self.ask(read, cx);
    }

    /// Whether `event` is one the queue follows.
    pub fn wants(event: &Event) -> bool {
        matches!(
            event,
            Event::QueueChanged { .. }
                | Event::SessionRuntime { .. }
                | Event::SessionInterrupt { .. }
        )
    }

    /// An engine event [`Self::wants`].
    pub fn on_event(&mut self, event: &Event, cx: &mut Context<Self>) {
        match event {
            Event::QueueChanged { session_id, .. } => {
                let read = self.board.on_queue_changed(session_id);
                self.ask(read, cx);
            }
            Event::SessionRuntime {
                session_id,
                queue_paused,
                waiting_for_slot,
                limit_paused,
                limit_hold,
                ..
            } => {
                self.board
                    .on_runtime(session_id, *queue_paused, *waiting_for_slot);
                self.board
                    .on_limit_runtime(session_id, *limit_paused, limit_hold.map(Into::into));
                cx.notify();
            }
            Event::SessionInterrupt { session_id, state } => {
                self.board.on_interrupt(session_id, *state);
                if *state == InterruptState::Confirmed {
                    tracing::debug!("the turn stopped");
                }
                cx.notify();
            }
            _ => {}
        }
    }

    /// The engine answered `request`.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<QueueReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        let next = self.board.on_answer(request, outcome);
        if let Some(editing) = &self.editing
            && self
                .board
                .cards()
                .iter()
                .all(|card| card.id != editing.card)
        {
            // The card went (sent, removed elsewhere) while being edited.
            self.leave_editor(cx);
        }
        self.ask(next, cx);
    }

    /// The bridge could not take `request`.
    pub fn refused(&mut self, request: RequestId, cx: &mut Context<Self>) {
        self.on_answer(request, Err(ActionError::Unavailable), cx);
    }

    /// `Esc` in the field during a turn: stop it.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        let request = self.board.stop();
        self.ask(request, cx);
    }

    // --- Keys of the field ----------------------------------------------------------------

    /// `Up` in the field: the last waiting card back into an empty field.
    /// `false` when that does not apply, so the key moves the caret.
    /// The card's text and files reach the field only once the engine has
    /// removed it (see [`Self::settle`]): before that a send could overtake
    /// the removal and deliver the message twice.
    pub fn take_back(&mut self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        let files = self.composer.update(cx, |composer, cx| {
            composer.model(cx).attachments().items().len()
        });
        let composer = self.composer.read(cx);
        let text_len = composer.input().read(cx).text().len();
        if !Board::can_take_back(text_len, files)
            || composer.is_sending()
            || composer.session() != self.board.session()
        {
            return false;
        }
        let Some(request) = self.board.take_back_last() else {
            return false;
        };
        self.ask(Some(request), cx);
        true
    }

    /// Hands the field what came back for its session and opens again an
    /// edit that was not saved. Runs from a frame: the field's input needs
    /// the window.
    fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Some((card, text)) = self.board.take_reopen() {
            if self.editing.is_none() && self.open_editor(card, Some(text.clone()), window, cx) {
                changed = true;
            } else {
                self.board.edit_left("", &text);
            }
        }
        let composer = self.composer.read(cx);
        // A message on its way empties the field when it is taken: wait.
        if let Some(session) = composer.session().cloned()
            && !composer.is_sending()
        {
            while let Some(back) = self.board.take_returned(&session) {
                let left = self.composer.update(cx, |composer, cx| {
                    composer.put_back(&back.text, &back.files, window, cx)
                });
                // Said again here: the answer may have come while another
                // session was open, and a copy must not go unexplained.
                match back.why {
                    Why::TakenBack => {}
                    Why::MaybeQueued => self
                        .board
                        .tell(Notice::Failed(OpKind::TakeBack, ActionError::Unknown)),
                    Why::EditNotSaved => self.board.tell(Notice::EditInField),
                }
                if left > 0 {
                    self.board.tell(Notice::FilesLeft(left));
                }
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// Whether [`Self::settle`] has anything to do.
    pub(crate) fn wants_settle(&self, cx: &App) -> bool {
        self.board.has_reopen()
            || self
                .composer
                .read(cx)
                .session()
                .is_some_and(|session| self.board.has_returned(session))
    }

    /// From a frame of the view: settles once the frame is drawn.
    pub(crate) fn settle_later(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wants_settle(cx) {
            cx.defer_in(window, |this, window, cx| this.settle(window, cx));
        }
    }

    /// The editor closes without its text being saved: an edit the user
    /// made goes into the field rather than away.
    fn leave_editor(&mut self, cx: &App) {
        if let Some(editing) = self.editing.take() {
            let typed = editing.input.read(cx).value().to_string();
            self.board.edit_left(&editing.original, &typed);
        }
    }

    /// `Ctrl+Up` in the field: focus onto the cards. `false` with none.
    pub fn enter_cards(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.board.select_last() {
            return false;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
        true
    }

    /// `Ctrl+Shift+Enter`: continue a paused queue. `false` when not paused.
    pub fn resume(&mut self, cx: &mut Context<Self>) -> bool {
        let request = self.board.resume();
        let asked = request.is_some();
        self.ask(request, cx);
        asked
    }

    /// `Alt+Enter`: switches what `Enter` does during a turn.
    pub fn toggle_enter_during_turn(&mut self, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            let setting = match composer.model(cx).enter_during_turn() {
                EnterDuringTurn::Queue => EnterDuringTurn::Steer,
                EnterDuringTurn::Steer => EnterDuringTurn::Queue,
            };
            composer.set_enter_during_turn(setting, cx);
        });
    }

    // --- Keys and buttons of the cards ---------------------------------------------------

    fn back_to_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.board.deselect();
        self.composer
            .update(cx, |composer, cx| composer.take_focus(window, cx));
        cx.notify();
    }

    fn on_previous(&mut self, _: &QueuePrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.board.select_by(-1);
        cx.notify();
    }

    fn on_next(&mut self, _: &QueueNext, window: &mut Window, cx: &mut Context<Self>) {
        if !self.board.select_by(1) {
            self.back_to_field(window, cx);
        }
        cx.notify();
    }

    fn on_back(&mut self, _: &QueueBack, window: &mut Window, cx: &mut Context<Self>) {
        self.back_to_field(window, cx);
    }

    fn selected_id(&self) -> Option<QueueItemId> {
        self.board.selected().map(|card| card.id)
    }

    fn on_move_up(&mut self, _: &QueueMoveUp, _: &mut Window, cx: &mut Context<Self>) {
        let request = self.selected_id().and_then(|id| self.board.move_by(id, -1));
        self.ask(request, cx);
    }

    fn on_move_down(&mut self, _: &QueueMoveDown, _: &mut Window, cx: &mut Context<Self>) {
        let request = self.selected_id().and_then(|id| self.board.move_by(id, 1));
        self.ask(request, cx);
    }

    fn on_remove(&mut self, _: &QueueRemove, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_id() {
            self.remove(id, cx);
        }
    }

    fn on_steer(&mut self, _: &QueueSteer, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_id() {
            self.steer(id, cx);
        }
    }

    fn on_edit(&mut self, _: &QueueEdit, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_id() {
            self.edit(id, window, cx);
        }
    }

    fn on_resume(&mut self, _: &QueueResume, _: &mut Window, cx: &mut Context<Self>) {
        self.resume(cx);
    }

    /// "Remove" on card `id`.
    pub fn remove(&mut self, id: QueueItemId, cx: &mut Context<Self>) {
        let request = self.board.cancel(id);
        self.ask(request, cx);
    }

    /// "Steer" on card `id`.
    pub fn steer(&mut self, id: QueueItemId, cx: &mut Context<Self>) {
        let request = self.board.steer(id);
        self.ask(request, cx);
    }

    /// "Edit" on card `id`: its text in an input in place of the card.
    pub fn edit(&mut self, id: QueueItemId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_editor(id, None, window, cx);
    }

    /// Opens the editor on card `id` with its text, or with `text` (an
    /// edit that was not saved). `false` when the card cannot be edited.
    fn open_editor(
        &mut self,
        id: QueueItemId,
        text: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(card) = self.board.cards().iter().find(|card| card.id == id) else {
            return false;
        };
        if !card.is_waiting() || self.board.is_busy(id) {
            return false;
        }
        let original = card.text.clone();
        let text = text.unwrap_or_else(|| original.clone());
        self.board.select(id);
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, EDIT_MAX_ROWS)
                .submit_on_enter(true)
        });
        input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = event {
                    this.save_edit(window, cx);
                }
            });
        self.editing = Some(Editing {
            card: id,
            original,
            input,
            _subscription: subscription,
        });
        cx.notify();
        true
    }

    /// Sends the edited text and goes back to the cards. The board keeps
    /// the text until the engine answers, so a refusal does not lose it.
    pub fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let text = editing.input.read(cx).value().to_string();
        let request = self.board.edit(editing.card, &text);
        if request.is_none() && !self.board.has_reopen() {
            // Not sent: the card left or is busy meanwhile. (Without a
            // link the board opens the edit again instead.)
            self.board.edit_left(&editing.original, &text);
        }
        window.focus(&self.focus_handle, cx);
        self.ask(request, cx);
    }

    fn cancel_edit(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    /// Whether focus is on the cards (an edit included).
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }
}
