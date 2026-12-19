//! The reader's place a feed in the background parked before letting its
//! history go, tied to the session it was read in: a pane that shows
//! another session since never goes to it.

use navak_core::model::SessionId;

use crate::feed::EntryKey;

/// Where the reader was in one session's feed. See the module documentation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParkedPlace(Option<(SessionId, EntryKey, f32)>);

impl ParkedPlace {
    /// Whether a place is parked.
    pub fn is_parked(&self) -> bool {
        self.0.is_some()
    }

    /// Parks `place` read in `session`; nothing without a session.
    pub fn park(&mut self, session: Option<&SessionId>, place: Option<(EntryKey, f32)>) {
        self.0 = session
            .zip(place)
            .map(|(id, (key, at))| (id.clone(), key, at));
    }

    /// The place parked in `session`, if that is where it was read.
    pub fn for_session(&self, session: Option<&SessionId>) -> Option<(EntryKey, f32)> {
        self.0
            .as_ref()
            .filter(|(id, _, _)| Some(id) == session)
            .map(|(_, key, at)| (key.clone(), *at))
    }

    /// The pane shows `session` now: a place read in another goes.
    pub fn select(&mut self, session: Option<&SessionId>) {
        if self
            .0
            .as_ref()
            .is_some_and(|(id, _, _)| Some(id) != session)
        {
            self.0 = None;
        }
    }

    /// Forgets the place.
    pub fn clear(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn session(id: &str) -> SessionId {
        SessionId(id.to_owned())
    }

    #[test]
    fn a_place_parked_in_one_session_never_applies_to_another() {
        let mut place = ParkedPlace::default();
        let key = EntryKey::Tool(Arc::from("t1"));
        place.park(Some(&session("a")), Some((key.clone(), 12.)));
        assert_eq!(place.for_session(Some(&session("a"))), Some((key, 12.)));
        place.select(Some(&session("b")));
        assert_eq!(
            place.for_session(Some(&session("b"))),
            None,
            "the place read in one session was taken to another"
        );
        assert!(
            !place.is_parked(),
            "a place of a session left stayed parked"
        );
    }
}
