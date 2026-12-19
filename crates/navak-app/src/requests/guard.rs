//! The guard against an answer nobody meant: a card that has just appeared
//! does not take presses yet, and a held key never answers.
//!
//! A card can appear under a finger already on its way down: the user types
//! `Enter` in the field just as a request opens, clicks where the card is
//! about to be, or holds a key that repeats. None of that is a decision
//! about this request. So every press and click on a card is checked here
//! against when the request it shows came on screen.
//!
//! "Came on screen" is any moment the card becomes answerable again, not
//! only a new request: the window comes back to the front, or the link to
//! the engine comes back. After a lost link, and after another session is
//! selected, the card waits for the engine's fresh list first: what it shows
//! may have closed meanwhile, and the request now waiting may be another.
//!
//! A click counts only when its press went down on the same showing of the
//! same request ([`Guard::generation`]): a press on a card that is then
//! replaced never clicks the one that took its place.
//!
//! [`ACTIVATION_DELAY`] is a starting value (`PLAN.md` proposes 400 ms with
//! no source to back it); the owner tunes it by measurement.

use std::time::{Duration, Instant};

use navak_core::request::RequestId;

/// How long a newly shown request ignores presses and clicks.
pub const ACTIVATION_DELAY: Duration = Duration::from_millis(400);

/// The request on the card and since when it counts.
#[derive(Clone, Debug)]
struct Shown {
    id: RequestId,
    at: Instant,
}

/// When the shown request came on screen. See the module documentation.
#[derive(Clone, Debug, Default)]
pub struct Guard {
    shown: Option<Shown>,
    /// Bumped whenever the card becomes answerable anew.
    generation: u64,
    /// The card waits for the engine's list before it takes an answer.
    awaiting_list: bool,
    /// The request and showing a mouse button went down on.
    press: Option<(RequestId, u64)>,
}

impl Guard {
    /// A guard with nothing shown.
    pub fn new() -> Self {
        Self::default()
    }

    /// The card shows `request` at `now` (or nothing). The clock restarts
    /// only when the request changes: a redraw of the same one does not
    /// hold it back again.
    pub fn show(&mut self, request: Option<&RequestId>, now: Instant) {
        match request {
            None => {
                if self.shown.take().is_some() {
                    self.renew();
                }
            }
            Some(id) if self.shown.as_ref().is_some_and(|shown| &shown.id == id) => {}
            Some(id) => {
                self.shown = Some(Shown {
                    id: id.clone(),
                    at: now,
                });
                self.renew();
            }
        }
    }

    /// Starts the clock again for the shown request, as if it had just
    /// come: the card was hidden (another session was open) and is back.
    pub fn reshow(&mut self, now: Instant) {
        if let Some(shown) = &mut self.shown {
            shown.at = now;
        }
        self.renew();
    }

    /// What the card shows of the same request changed under the user (its
    /// whole input arrived, and with it the buttons that allow): a press
    /// already on its way was aimed at the card as it was.
    pub fn content_changed(&mut self, now: Instant) {
        self.reshow(now);
    }

    /// The window became the active one again: what is under the pointer
    /// or the keyboard was not aimed at the card.
    pub fn window_activated(&mut self, now: Instant) {
        self.reshow(now);
    }

    /// The link to the engine came up (`true`) or went down. Down, the card
    /// takes nothing until a list read on a new connection arrives.
    pub fn link_changed(&mut self, up: bool) {
        if !up {
            self.awaiting_list = true;
            self.renew();
        }
    }

    /// Another session was selected (`now`): its requests were cached while
    /// it was in the background. Returns `true`: the caller asks the engine
    /// for the list, and the card takes nothing until it arrives.
    pub fn session_selected(&mut self, now: Instant) -> bool {
        self.show(None, now);
        self.awaiting_list = true;
        true
    }

    /// The engine's full list arrived (`now`). A card waiting for it starts
    /// its clock from here.
    pub fn list_arrived(&mut self, now: Instant) {
        if std::mem::take(&mut self.awaiting_list) {
            self.reshow(now);
        }
    }

    /// Whether the card waits for the engine's list.
    pub fn awaiting_list(&self) -> bool {
        self.awaiting_list
    }

    /// A mouse button went down on the card at `now`. Only a press the
    /// card would take is kept, tied to this showing of its request.
    pub fn press(&mut self, now: Instant) {
        self.press = self
            .shown
            .as_ref()
            .filter(|shown| self.allows(&shown.id, now, false))
            .map(|shown| (shown.id.clone(), self.generation));
    }

    /// A click on the card's button for `request` was released at `now`.
    /// It counts once, and only when its press went down on this showing
    /// of `request`.
    pub fn click(&mut self, request: &RequestId, now: Instant) -> bool {
        let press = self.press.take();
        press.is_some_and(|(pressed, generation)| {
            &pressed == request && generation == self.generation
        }) && self.allows(request, now, false)
    }

    /// Which showing of a request the card is; it changes whenever the card
    /// becomes answerable anew, so the window can give its elements new
    /// identities and no pointer gesture carries over.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn renew(&mut self) {
        self.generation += 1;
        self.press = None;
    }

    /// Whether a press on the card for `request` at `now` counts. `held`
    /// is a key repeat. A press for another request than the one shown
    /// never counts, nor any while the card waits for the engine's list.
    pub fn allows(&self, request: &RequestId, now: Instant, held: bool) -> bool {
        if held || self.awaiting_list {
            return false;
        }
        match &self.shown {
            Some(shown) => {
                &shown.id == request && now.saturating_duration_since(shown.at) >= ACTIVATION_DELAY
            }
            None => false,
        }
    }

    /// When presses start to count, if a request is shown and the card is
    /// not waiting for the engine's list.
    pub fn ready_at(&self) -> Option<Instant> {
        if self.awaiting_list {
            return None;
        }
        self.shown.as_ref().map(|shown| shown.at + ACTIVATION_DELAY)
    }
}
