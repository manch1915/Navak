//! What the bridge remembers about the window's copy of the session list, so
//! it knows when the list must be read again (`docs/ipc.md`, «Список
//! сессий»). Pure logic: the reads themselves are in [`super::link`].

use navak_ipc::Event;

/// Rows per `sessions.summaries` page. 5 000 sessions are five pages; a page
/// of about 200 bytes a row stays far below the 8 MiB frame limit, and fewer
/// round trips matter more than smaller replies on a local pipe.
pub(crate) const PAGE_LIMIT: u32 = 1000;

/// The revision the window's list reflects, as far as the bridge knows.
///
/// Everything the window gets about the list passes through the bridge, in
/// order and without drops, so the bridge can follow the same revision the
/// window's model ends up at without asking it.
#[derive(Debug, Default)]
pub(crate) struct SummarySync {
    /// `None` until a read finished, and again while one is under way: an
    /// interrupted read leaves the window halfway, so only a new full read
    /// may follow.
    revision: Option<u64>,
}

/// What to do with a summary event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventAction {
    /// Hand it to the window.
    Forward,
    /// Already covered by what the window has.
    Ignore,
    /// Read the whole list again instead (`summary.reset`).
    Reload,
}

impl SummarySync {
    /// The revision of the window's list, if it is complete.
    pub(crate) fn revision(&self) -> Option<u64> {
        self.revision
    }

    /// A full read starts; until it finishes the window's list is partial.
    pub(crate) fn read_started(&mut self) {
        self.revision = None;
    }

    /// A full read finished; `base` is the revision of its first page.
    pub(crate) fn read_finished(&mut self, base: u64) {
        self.revision = Some(base);
    }

    /// Whether the engine's list at revision `current` (a `limit: 0` read
    /// after reconnecting) differs from the window's.
    pub(crate) fn needs_read(&self, current: u64) -> bool {
        self.revision != Some(current)
    }

    /// Classifies an event and follows its revision. Events other than
    /// `summary.*` are always forwarded.
    pub(crate) fn on_event(&mut self, event: &Event) -> EventAction {
        match *event {
            Event::SummaryChanged { revision, .. } | Event::SummaryRemoved { revision, .. } => {
                if let Some(current) = self.revision.as_mut() {
                    *current = (*current).max(revision);
                }
                EventAction::Forward
            }
            Event::SummaryReset { revision } => {
                if self.revision.is_some_and(|current| revision <= current) {
                    EventAction::Ignore
                } else {
                    EventAction::Reload
                }
            }
            _ => EventAction::Forward,
        }
    }
}

#[cfg(test)]
mod tests {
    use navak_core::model::SessionId;

    use super::*;

    fn removed(revision: u64) -> Event {
        Event::SummaryRemoved {
            revision,
            session_id: SessionId("a".to_owned()),
        }
    }

    #[test]
    fn nothing_is_known_before_the_first_read() {
        let sync = SummarySync::default();
        assert_eq!(sync.revision(), None);
        assert!(sync.needs_read(0));
    }

    #[test]
    fn events_raise_the_revision_and_a_matching_check_needs_no_read() {
        let mut sync = SummarySync::default();
        sync.read_started();
        sync.read_finished(10);
        assert_eq!(sync.on_event(&removed(12)), EventAction::Forward);
        assert_eq!(sync.on_event(&removed(11)), EventAction::Forward);
        assert_eq!(sync.revision(), Some(12));
        assert!(!sync.needs_read(12));
        assert!(sync.needs_read(13), "a lost tail of events is detected");
    }

    #[test]
    fn an_interrupted_read_always_needs_a_new_one() {
        let mut sync = SummarySync::default();
        sync.read_finished(10);
        sync.read_started();
        assert!(sync.needs_read(10));
    }

    #[test]
    fn only_a_newer_reset_reloads() {
        let mut sync = SummarySync::default();
        sync.read_finished(10);
        assert_eq!(
            sync.on_event(&Event::SummaryReset { revision: 10 }),
            EventAction::Ignore
        );
        assert_eq!(
            sync.on_event(&Event::SummaryReset { revision: 11 }),
            EventAction::Reload
        );
    }
}
