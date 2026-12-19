//! Which masked secrets the owner asked to see, and for how long.
//!
//! A secret is shown only in this window, only while asked: it hides by
//! itself after [`SHOW_FOR`], when the window loses focus, when the row
//! changes or on «hide all shown secrets».

use std::time::{Duration, Instant};

use crate::feed::EntryId;

/// How long a shown secret stays shown.
pub const SHOW_FOR: Duration = Duration::from_secs(20);

/// Secrets shown: row, the secret's place among the row's secrets, and
/// when it hides.
#[derive(Debug, Default)]
pub struct Reveals {
    shown: Vec<(EntryId, usize, Instant)>,
}

impl Reveals {
    /// Whether secret `n` of row `id` is shown.
    pub fn is_shown(&self, id: EntryId, n: usize) -> bool {
        self.shown.iter().any(|&(row, at, _)| row == id && at == n)
    }

    /// Shows secret `n` of row `id` from `now` for [`SHOW_FOR`].
    pub fn show(&mut self, id: EntryId, n: usize, now: Instant) {
        self.hide(id, n);
        self.shown.push((id, n, now + SHOW_FOR));
    }

    /// Hides secret `n` of row `id`; whether it was shown.
    pub fn hide(&mut self, id: EntryId, n: usize) -> bool {
        let before = self.shown.len();
        self.shown.retain(|&(row, at, _)| !(row == id && at == n));
        self.shown.len() != before
    }

    /// Shows secret `n` of row `id`, or hides it when shown; whether it is
    /// shown now.
    pub fn toggle(&mut self, id: EntryId, n: usize, now: Instant) -> bool {
        if self.hide(id, n) {
            false
        } else {
            self.show(id, n, now);
            true
        }
    }

    /// Hides the secrets of row `id`: its text changed, and its secrets
    /// may stand in other places.
    pub fn forget_row(&mut self, id: EntryId) -> bool {
        let before = self.shown.len();
        self.shown.retain(|&(row, _, _)| row != id);
        self.shown.len() != before
    }

    /// Hides every shown secret; whether any was shown.
    pub fn hide_all(&mut self) -> bool {
        let any = !self.shown.is_empty();
        self.shown.clear();
        any
    }

    /// Hides the secrets whose time is up at `now`; whether any hid.
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.shown.len();
        self.shown.retain(|&(_, _, until)| until > now);
        self.shown.len() != before
    }

    /// When the next shown secret hides.
    pub fn next_expiry(&self) -> Option<Instant> {
        self.shown.iter().map(|&(_, _, until)| until).min()
    }

    /// The first secret of row `id` (of `count`) not shown yet: what the
    /// keyboard shows next.
    pub fn next_hidden(&self, id: EntryId, count: usize) -> Option<usize> {
        (0..count).find(|&n| !self.is_shown(id, n))
    }

    /// The secret of row `id` shown last: what the keyboard copies.
    pub fn latest(&self, id: EntryId) -> Option<usize> {
        self.shown
            .iter()
            .rev()
            .find(|&&(row, _, _)| row == id)
            .map(|&(_, n, _)| n)
    }

    /// Whether nothing is shown.
    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }
}
