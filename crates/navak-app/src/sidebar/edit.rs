//! Rules of the panel's session actions that need no window: what a typed
//! title becomes, and how long an archive can be undone.

use std::time::{Duration, Instant};

use navak_core::model::SessionId;

/// The longest title the engine keeps, counted in characters after runs of
/// whitespace became one space (`docs/ipc.md`, `sessions.rename`).
pub const MAX_TITLE_CHARS: usize = 200;

/// How long an archive can be taken back with `Ctrl+Z` or the button in the
/// notice. Long enough to notice the wrong row went, short enough that a
/// `Ctrl+Z` meant for something else much later does not bring back an old
/// session.
pub const UNDO_WINDOW: Duration = Duration::from_secs(20);

/// A typed title is longer than the engine keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleTooLong {
    /// Its length in characters, as the engine would count it.
    pub chars: usize,
}

/// What to send for the text typed into a row's title field: the title as
/// the engine will store it (whitespace runs collapsed), or `None` for an
/// empty field, which brings back the automatic title.
pub fn title_for_rename(text: &str) -> Result<Option<String>, TitleTooLong> {
    let title = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars = title.chars().count();
    if chars > MAX_TITLE_CHARS {
        return Err(TitleTooLong { chars });
    }
    Ok((!title.is_empty()).then_some(title))
}

/// The last archive, while it can still be undone.
#[derive(Debug, Default)]
pub struct Undo {
    last: Option<(SessionId, Instant)>,
}

impl Undo {
    /// `id` went into the archive at `at`; an older offer is gone.
    pub fn offer(&mut self, id: SessionId, at: Instant) {
        self.last = Some((id, at));
    }

    /// The session to bring back at `now`, if the offer is still open.
    /// Taking it closes the offer.
    pub fn take(&mut self, now: Instant) -> Option<SessionId> {
        let (id, at) = self.last.take()?;
        (now.saturating_duration_since(at) <= UNDO_WINDOW).then_some(id)
    }

    /// Whether `id` is the session the open offer is about.
    pub fn is_offered(&self, id: &SessionId, now: Instant) -> bool {
        self.last.as_ref().is_some_and(|(offered, at)| {
            offered == id && now.saturating_duration_since(*at) <= UNDO_WINDOW
        })
    }

    /// Closes the offer, e.g. when the session came back another way.
    pub fn forget(&mut self, id: &SessionId) {
        if self.last.as_ref().is_some_and(|(offered, _)| offered == id) {
            self.last = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_collapses_and_an_empty_field_means_the_automatic_title() {
        assert_eq!(
            title_for_rename("  Новое \t имя \n"),
            Ok(Some("Новое имя".to_owned()))
        );
        assert_eq!(title_for_rename(""), Ok(None));
        assert_eq!(title_for_rename(" \t "), Ok(None));
    }

    #[test]
    fn the_limit_counts_characters_after_collapsing() {
        let at_limit = "ё".repeat(MAX_TITLE_CHARS);
        assert_eq!(title_for_rename(&at_limit), Ok(Some(at_limit.clone())));
        // Spaces that collapse do not count against the limit.
        let padded = format!("{}   {}", "a".repeat(100), "b".repeat(99));
        assert!(title_for_rename(&padded).is_ok());
        assert_eq!(
            title_for_rename(&"ё".repeat(MAX_TITLE_CHARS + 1)),
            Err(TitleTooLong {
                chars: MAX_TITLE_CHARS + 1
            })
        );
    }

    #[test]
    fn an_archive_can_be_undone_once_within_the_window() {
        let start = Instant::now();
        let id = SessionId("a".to_owned());
        let mut undo = Undo::default();
        assert_eq!(undo.take(start), None);
        undo.offer(id.clone(), start);
        assert!(undo.is_offered(&id, start + UNDO_WINDOW));
        assert_eq!(undo.take(start + Duration::from_secs(1)), Some(id));
        assert_eq!(undo.take(start + Duration::from_secs(1)), None, "once");
    }

    #[test]
    fn a_late_undo_or_a_newer_archive_closes_the_old_offer() {
        let start = Instant::now();
        let (a, b) = (SessionId("a".to_owned()), SessionId("b".to_owned()));
        let mut undo = Undo::default();
        undo.offer(a.clone(), start);
        assert_eq!(
            undo.take(start + UNDO_WINDOW + Duration::from_millis(1)),
            None
        );
        undo.offer(a.clone(), start);
        undo.offer(b.clone(), start);
        assert!(!undo.is_offered(&a, start));
        undo.forget(&a);
        assert_eq!(undo.take(start), Some(b), "forgetting another keeps it");
    }
}
