//! The split window: up to four sessions side by side.
//!
//! Each pane ([`pane::Pane`]) holds everything of one session that the
//! window used to hold once: the feed, the message field with its queue
//! and switches, and the request card. Where the panes stand, which has
//! the focus and the file the layout is kept in is [`layout`], without
//! GPUI; [`view`] draws it on resizable rows and columns.
//!
//! Two things keep the panes apart. The bridge reads each pane's feed under
//! the pane's slot ([`crate::engine::FeedTicket`]), and every request a pane
//! sends carries the slot and a generation in its id ([`request_base`]),
//! so an answer finds the pane that asked, never one opened later in the
//! same place. And an answer to an agent's request leaves only from the
//! pane with the focus, for the session that pane shows
//! ([`admit_answer`]): a key pressed with the focus in one pane can never
//! answer the request of another.

pub mod bench;
pub mod layout;
pub mod pane;
pub mod probe;
pub mod strings;
pub mod view;

use gpui_kit::{App, KeyBinding};
use navak_core::model::SessionId;

use crate::engine::{ActionRequest, RequestId, SessionAction};
use crate::sidebar::WINDOW_CONTEXT;

gpui_kit::actions!(
    split,
    [
        /// Opens the selected session in a pane beside the others.
        OpenBeside,
        /// Gives the focus to the first pane.
        FocusPane1,
        /// Gives the focus to the second pane.
        FocusPane2,
        /// Gives the focus to the third pane.
        FocusPane3,
        /// Gives the focus to the fourth pane.
        FocusPane4,
        /// Closes the pane with the focus.
        ClosePane,
        /// Keeps the pane with the focus only.
        LeaveSplit,
        /// Swaps the pane with the focus and the next one.
        SwapPanes,
    ]
);

/// Open beside, as VS Code splits an editor.
pub const OPEN_BESIDE_KEYS: &str = "ctrl-\\";
/// Close the pane, as an editor tab closes.
pub const CLOSE_PANE_KEYS: &str = "ctrl-w";
/// Leave the split: one pane again.
pub const LEAVE_SPLIT_KEYS: &str = "ctrl-shift-\\";

/// Registers the split's keys. Call once after `gpui_kit::init`.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The keys [`bind_keys`] registers. `Alt+digit` is free everywhere in the
/// window (the request card's digits come without `Alt`), and no binding
/// takes `Ctrl+Alt+↑↓`, which the text field keeps.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(OPEN_BESIDE_KEYS, OpenBeside, Some(WINDOW_CONTEXT)),
        KeyBinding::new("alt-1", FocusPane1, Some(WINDOW_CONTEXT)),
        KeyBinding::new("alt-2", FocusPane2, Some(WINDOW_CONTEXT)),
        KeyBinding::new("alt-3", FocusPane3, Some(WINDOW_CONTEXT)),
        KeyBinding::new("alt-4", FocusPane4, Some(WINDOW_CONTEXT)),
        KeyBinding::new(CLOSE_PANE_KEYS, ClosePane, Some(WINDOW_CONTEXT)),
        KeyBinding::new(LEAVE_SPLIT_KEYS, LeaveSplit, Some(WINDOW_CONTEXT)),
    ]
}

/// Where the slot sits in a request id: above the generation and the
/// count, below every kind's range (`1 << 58` and up).
const SLOT_SHIFT: u32 = 48;
/// Where the generation sits in a request id: above the count.
const GENERATION_SHIFT: u32 = 36;
/// Generations a slot counts through before it starts again; a pane
/// opened 4,096 times in one place shares ids with one long closed.
const GENERATIONS: u64 = 1 << (SLOT_SHIFT - GENERATION_SHIFT);

/// The first request id of the pane in `slot` opened for the
/// `generation`-th time: every view of the pane draws its ids above it, so
/// [`owner_of`] tells from an answer which pane asked.
pub fn request_base(slot: u8, generation: u64) -> u64 {
    (u64::from(slot) << SLOT_SHIFT) | ((generation % GENERATIONS) << GENERATION_SHIFT)
}

/// The slot and generation a request id of a pane's view carries.
pub fn owner_of(request: RequestId) -> (u8, u64) {
    let slot = ((request.0 >> SLOT_SHIFT) & 0xF) as u8;
    let generation = (request.0 >> GENERATION_SHIFT) % GENERATIONS;
    (slot, generation)
}

/// Whether `request` was drawn by the pane in `slot` opened for the
/// `generation`-th time.
pub fn asked_by(request: RequestId, slot: u8, generation: u64) -> bool {
    owner_of(request) == (slot, generation % GENERATIONS)
}

/// Whether a request of the card of the pane in `from` may go to the
/// engine. An answer leaves only from the pane with the focus (`focused`),
/// for the session that pane shows; a read of a request's input, which
/// changes nothing, may come from any pane for its own session.
pub fn admit_answer(
    request: &ActionRequest,
    from: u8,
    focused: u8,
    shown: Option<&SessionId>,
) -> bool {
    let own = shown == Some(&request.session);
    match request.action {
        SessionAction::Answer(_) => own && from == focused,
        _ => own,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{ANSWER_REQUESTS, Answer, MESSAGE_REQUESTS};
    use navak_core::request::{RequestAnswer, RequestDecision, RequestId as AgentRequest};

    fn id(name: &str) -> SessionId {
        SessionId(name.to_owned())
    }

    fn answer(session: &str) -> ActionRequest {
        ActionRequest {
            request: RequestId(ANSWER_REQUESTS + request_base(0, 1) + 1),
            session: id(session),
            action: SessionAction::Answer(Box::new(Answer {
                request: AgentRequest("r1".to_owned()),
                answer: RequestAnswer::new(RequestDecision::AllowOnce),
                remember: None,
            })),
        }
    }

    #[test]
    fn an_answer_leaves_only_from_the_focused_pane_for_its_own_session() {
        // Pane A (slot 0) shows "a" and has the focus; pane B (slot 1)
        // shows "b".
        let a = id("a");
        let b = id("b");
        assert!(admit_answer(&answer("a"), 0, 0, Some(&a)));
        // B's card cannot answer while A has the focus, not even its own.
        assert!(!admit_answer(&answer("b"), 1, 0, Some(&b)));
        // A key in A never reaches B's request.
        assert!(!admit_answer(&answer("b"), 0, 0, Some(&a)));
        // Once B has the focus, it answers its own.
        assert!(admit_answer(&answer("b"), 1, 1, Some(&b)));
        // A pane with no session answers nothing.
        assert!(!admit_answer(&answer("a"), 0, 0, None));
    }

    #[test]
    fn reading_an_input_needs_no_focus() {
        let read = ActionRequest {
            request: RequestId(ANSWER_REQUESTS + 5),
            session: id("b"),
            action: SessionAction::RequestInput(AgentRequest("r1".to_owned())),
        };
        assert!(admit_answer(&read, 1, 0, Some(&id("b"))));
        assert!(!admit_answer(&read, 1, 0, Some(&id("c"))));
    }

    #[test]
    fn an_id_names_its_pane_within_every_range() {
        for kind in [
            0,
            ANSWER_REQUESTS,
            MESSAGE_REQUESTS,
            MESSAGE_REQUESTS + (1 << 61),
        ] {
            for slot in 0..4u8 {
                for generation in [0, 1, 4095] {
                    let request = RequestId(kind + request_base(slot, generation) + 1234);
                    assert_eq!(owner_of(request), (slot, generation), "{kind:#x}");
                }
            }
        }
        // A pane opened once more in the same place counts as another.
        assert_ne!(request_base(2, 1), request_base(2, 2));
        assert_eq!(request_base(2, GENERATIONS), request_base(2, 0));
    }
}
