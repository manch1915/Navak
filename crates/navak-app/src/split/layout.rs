//! The split window's layout as data, without GPUI: which sessions show in
//! which pane, where each pane sits, how large the rows and columns are,
//! which pane has the focus, and the file it is kept in between runs.
//!
//! Panes go in reading order, in rows of two: one pane fills the window;
//! two stand side by side; a third goes under them across the whole width;
//! a fourth makes a 2×2 grid. A pane's place in that order is its number
//! (`Alt+1…4`). Each pane also has a *slot* that stays while it lives: the
//! bridge reads its feed under that slot and its requests carry it
//! (`super::request_base`), so moving panes around never mixes their
//! answers.
//!
//! A session shows in one pane at most: opening it again focuses the pane
//! that has it.

use navak_core::model::SessionId;
use serde_json::{Value, json};

/// Panes at most.
pub const MAX_PANES: usize = crate::engine::FEED_SLOTS as usize;

/// The smallest share of a row or column a divider may leave.
pub const MIN_SHARE: f32 = 0.2;

/// One pane: its slot and the session it shows, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneEntry {
    /// Stays while the pane lives: names its feed and its requests.
    pub slot: u8,
    /// The session shown; a pane may stand empty until one is picked.
    pub session: Option<SessionId>,
}

/// How large the rows and columns are, as shares of the window's width
/// and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shares {
    /// The top row's share of the height, when there are two rows.
    pub top: f32,
    /// The left pane's share of the width in the top row and the bottom
    /// row.
    pub left: [f32; 2],
}

impl Default for Shares {
    fn default() -> Self {
        Self {
            top: 0.5,
            left: [0.5, 0.5],
        }
    }
}

/// What opening a session did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    /// It showed in another pane already: that pane has the focus now.
    Focused(usize),
    /// It shows in this pane now, which has the focus.
    Shown(usize),
    /// Four panes stand already; nothing changed.
    Full,
}

/// The layout. See the module documentation.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    panes: Vec<PaneEntry>,
    focus: usize,
    shares: Shares,
}

impl Default for Layout {
    fn default() -> Self {
        Self::new()
    }
}

impl Layout {
    /// One empty pane in slot 0.
    pub fn new() -> Self {
        Self {
            panes: vec![PaneEntry {
                slot: 0,
                session: None,
            }],
            focus: 0,
            shares: Shares::default(),
        }
    }

    /// The panes in reading order.
    pub fn panes(&self) -> &[PaneEntry] {
        &self.panes
    }

    /// How many panes stand.
    pub fn len(&self) -> usize {
        self.panes.len()
    }

    /// Never: one pane always stands.
    pub fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    /// Whether more than one pane stands.
    pub fn is_split(&self) -> bool {
        self.panes.len() > 1
    }

    /// The number of the pane with the focus.
    pub fn focus(&self) -> usize {
        self.focus
    }

    /// The pane with the focus.
    pub fn focused(&self) -> &PaneEntry {
        // `focus` is kept within `panes`, which is never empty.
        &self.panes[self.focus.min(self.panes.len() - 1)]
    }

    /// The slot of the pane with the focus.
    pub fn focused_slot(&self) -> u8 {
        self.focused().slot
    }

    /// The number of the pane in `slot`.
    pub fn position_of_slot(&self, slot: u8) -> Option<usize> {
        self.panes.iter().position(|pane| pane.slot == slot)
    }

    /// The number of the pane that shows `session`.
    pub fn position_of(&self, session: &SessionId) -> Option<usize> {
        self.panes
            .iter()
            .position(|pane| pane.session.as_ref() == Some(session))
    }

    /// The rows and columns.
    pub fn shares(&self) -> Shares {
        self.shares
    }

    /// The rows of panes, as numbers: one or two rows of one or two.
    pub fn rows(&self) -> Vec<Vec<usize>> {
        (0..self.panes.len())
            .collect::<Vec<_>>()
            .chunks(2)
            .map(<[usize]>::to_vec)
            .collect()
    }

    /// Gives the focus to pane `position`; `false` when there is none.
    pub fn focus_pane(&mut self, position: usize) -> bool {
        if position < self.panes.len() {
            self.focus = position;
            true
        } else {
            false
        }
    }

    /// Shows `session` in the pane with the focus, unless another pane
    /// shows it already: then that one takes the focus.
    pub fn open(&mut self, session: SessionId) -> Opened {
        if let Some(at) = self.position_of(&session) {
            self.focus = at;
            return Opened::Focused(at);
        }
        let focus = self.focus;
        self.panes[focus].session = Some(session);
        Opened::Shown(focus)
    }

    /// Opens `session` in a new pane after the others, in the lowest free
    /// slot, and focuses it; a session shown already only takes the focus.
    pub fn open_beside(&mut self, session: SessionId) -> Opened {
        if let Some(at) = self.position_of(&session) {
            self.focus = at;
            return Opened::Focused(at);
        }
        if self.panes.len() >= MAX_PANES {
            return Opened::Full;
        }
        // An empty focused pane is used rather than adding another.
        if self.panes[self.focus].session.is_none() {
            let focus = self.focus;
            self.panes[focus].session = Some(session);
            return Opened::Shown(focus);
        }
        let Some(slot) = self.free_slot() else {
            return Opened::Full;
        };
        self.panes.push(PaneEntry {
            slot,
            session: Some(session),
        });
        self.focus = self.panes.len() - 1;
        Opened::Shown(self.focus)
    }

    /// The lowest slot no pane holds.
    fn free_slot(&self) -> Option<u8> {
        (0..MAX_PANES as u8).find(|slot| self.position_of_slot(*slot).is_none())
    }

    /// Closes pane `position` and returns its entry; the last pane is never
    /// closed. The focus moves to the pane before it, or stays on its own.
    pub fn close(&mut self, position: usize) -> Option<PaneEntry> {
        if self.panes.len() <= 1 || position >= self.panes.len() {
            return None;
        }
        let closed = self.panes.remove(position);
        if self.focus > position
            || (self.focus == position && position > 0)
            || self.focus >= self.panes.len()
        {
            self.focus = self.focus.saturating_sub(1);
        }
        Some(closed)
    }

    /// Keeps the pane with the focus only; returns the others.
    pub fn leave_split(&mut self) -> Vec<PaneEntry> {
        let kept = self.panes.remove(self.focus);
        let closed = std::mem::replace(&mut self.panes, vec![kept]);
        self.focus = 0;
        closed
    }

    /// Swaps the sessions of the pane with the focus and the pane after it
    /// (the first after the last) by swapping the panes' places; the focus
    /// goes with its pane. `false` with one pane.
    pub fn swap_with_next(&mut self) -> bool {
        if self.panes.len() < 2 {
            return false;
        }
        let other = (self.focus + 1) % self.panes.len();
        self.panes.swap(self.focus, other);
        self.focus = other;
        true
    }

    /// Sets the top row's share; kept within [`MIN_SHARE`] of the edges.
    pub fn set_top(&mut self, share: f32) {
        self.shares.top = clamp_share(share);
    }

    /// Sets the left pane's share of row `row`.
    pub fn set_left(&mut self, row: usize, share: f32) {
        if let Some(left) = self.shares.left.get_mut(row) {
            *left = clamp_share(share);
        }
    }

    /// Forgets a session that is gone: its pane stands empty.
    pub fn forget(&mut self, session: &SessionId) -> Option<usize> {
        let at = self.position_of(session)?;
        self.panes[at].session = None;
        Some(at)
    }

    /// The file's bytes: `{"version":1,"panes":["<session id>"|null,…],
    /// "focus":n,"top":f,"left":[f,f]}`.
    pub fn encode(&self) -> Vec<u8> {
        let panes: Vec<Value> = self
            .panes
            .iter()
            .map(|pane| {
                pane.session
                    .as_ref()
                    .map_or(Value::Null, |id| Value::from(id.0.clone()))
            })
            .collect();
        let file = json!({
            "version": VERSION,
            "panes": panes,
            "focus": self.focus,
            "top": self.shares.top,
            "left": self.shares.left,
        });
        serde_json::to_vec_pretty(&file).unwrap_or_default()
    }

    /// The layout of a file's bytes, with the panes of sessions that no
    /// longer exist (`exists` says no) left out; `None` for bytes that are
    /// not a layout. Slots are given anew in order.
    pub fn decode(bytes: &[u8], exists: impl Fn(&SessionId) -> bool) -> Option<Self> {
        let file: Value = serde_json::from_slice(bytes).ok()?;
        if file.get("version")?.as_u64()? != VERSION {
            return None;
        }
        let saved: Vec<Option<String>> = file
            .get("panes")?
            .as_array()?
            .iter()
            .map(|pane| pane.as_str().map(str::to_owned))
            .collect();
        let share = |value: Option<&Value>| value.and_then(Value::as_f64).unwrap_or(0.5) as f32;
        let focus = file.get("focus").and_then(Value::as_u64).unwrap_or(0) as usize;
        let left = file.get("left").and_then(Value::as_array);
        let left = [
            share(left.and_then(|left| left.first())),
            share(left.and_then(|left| left.get(1))),
        ];
        let top = share(file.get("top"));
        let focused = saved.get(focus).cloned().flatten();
        let mut sessions: Vec<SessionId> = Vec::new();
        for id in saved.into_iter().flatten().map(SessionId) {
            if exists(&id) && !sessions.contains(&id) && sessions.len() < MAX_PANES {
                sessions.push(id);
            }
        }
        if sessions.is_empty() {
            return None;
        }
        let focus = focused
            .and_then(|id| sessions.iter().position(|s| s.0 == id))
            .unwrap_or(0);
        let panes = sessions
            .into_iter()
            .enumerate()
            .map(|(slot, session)| PaneEntry {
                slot: slot as u8,
                session: Some(session),
            })
            .collect();
        Some(Self {
            panes,
            focus,
            shares: Shares {
                top: clamp_share(top),
                left: [clamp_share(left[0]), clamp_share(left[1])],
            },
        })
    }
}

/// The format of the file.
const VERSION: u64 = 1;

/// Where the layout lives under the data folder.
pub fn path_in(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("window").join("split.json")
}

fn clamp_share(share: f32) -> f32 {
    if share.is_finite() {
        share.clamp(MIN_SHARE, 1. - MIN_SHARE)
    } else {
        0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> SessionId {
        SessionId(name.to_owned())
    }

    fn sessions(layout: &Layout) -> Vec<Option<&str>> {
        layout
            .panes()
            .iter()
            .map(|pane| pane.session.as_ref().map(SessionId::as_str))
            .collect()
    }

    fn four() -> Layout {
        let mut layout = Layout::new();
        layout.open(id("a"));
        for name in ["b", "c", "d"] {
            assert!(matches!(layout.open_beside(id(name)), Opened::Shown(_)));
        }
        layout
    }

    #[test]
    fn one_two_three_and_four_panes_go_in_rows_of_two() {
        let mut layout = Layout::new();
        assert_eq!(layout.rows(), vec![vec![0]]);
        layout.open(id("a"));
        layout.open_beside(id("b"));
        assert_eq!(layout.rows(), vec![vec![0, 1]]);
        layout.open_beside(id("c"));
        assert_eq!(layout.rows(), vec![vec![0, 1], vec![2]]);
        layout.open_beside(id("d"));
        assert_eq!(layout.rows(), vec![vec![0, 1], vec![2, 3]]);
        assert_eq!(layout.focus(), 3, "the new pane has the focus");
        assert_eq!(layout.open_beside(id("e")), Opened::Full);
        assert_eq!(layout.len(), 4);
    }

    #[test]
    fn a_session_shows_in_one_pane_only() {
        let mut layout = four();
        layout.focus_pane(0);
        assert_eq!(layout.open_beside(id("c")), Opened::Focused(2));
        assert_eq!(layout.open(id("b")), Opened::Focused(1));
        assert_eq!(layout.focus(), 1);
        assert_eq!(
            sessions(&layout),
            vec![Some("a"), Some("b"), Some("c"), Some("d")]
        );
        // Another session goes into the focused pane.
        assert_eq!(layout.open(id("x")), Opened::Shown(1));
        assert_eq!(sessions(&layout)[1], Some("x"));
    }

    #[test]
    fn an_empty_focused_pane_takes_the_session_opened_beside() {
        let mut layout = Layout::new();
        assert_eq!(layout.open_beside(id("a")), Opened::Shown(0));
        assert_eq!(layout.len(), 1);
    }

    #[test]
    fn closing_moves_the_focus_and_frees_the_slot() {
        let mut layout = four();
        layout.focus_pane(1);
        let closed = layout.close(1).map(|pane| pane.slot);
        assert_eq!(closed, Some(1));
        assert_eq!(layout.focus(), 0);
        assert_eq!(sessions(&layout), vec![Some("a"), Some("c"), Some("d")]);
        // The freed slot is taken by the next pane opened.
        layout.open_beside(id("e"));
        assert_eq!(layout.focused_slot(), 1);
        // The focus on a later pane keeps pointing at it.
        layout.focus_pane(3);
        layout.close(0);
        assert_eq!(layout.focused().session, Some(id("e")));
        // The last pane stays.
        let mut one = Layout::new();
        assert_eq!(one.close(0), None);
    }

    #[test]
    fn leaving_the_split_keeps_the_focused_pane() {
        let mut layout = four();
        layout.focus_pane(2);
        let closed: Vec<u8> = layout.leave_split().iter().map(|pane| pane.slot).collect();
        assert_eq!(closed, vec![0, 1, 3]);
        assert_eq!(sessions(&layout), vec![Some("c")]);
        assert_eq!(layout.focus(), 0);
        assert!(!layout.is_split());
    }

    #[test]
    fn swapping_moves_the_focused_pane_and_its_slot() {
        let mut layout = four();
        layout.focus_pane(3);
        assert!(layout.swap_with_next());
        assert_eq!(
            sessions(&layout),
            vec![Some("d"), Some("b"), Some("c"), Some("a")]
        );
        assert_eq!(layout.focus(), 0);
        assert_eq!(layout.focused_slot(), 3, "the slot goes with its pane");
        assert!(!Layout::new().swap_with_next());
    }

    #[test]
    fn focus_beyond_the_panes_is_refused() {
        let mut layout = four();
        layout.close(3);
        assert!(!layout.focus_pane(3));
        assert!(layout.focus_pane(2));
    }

    #[test]
    fn shares_stay_away_from_the_edges() {
        let mut layout = Layout::new();
        layout.set_top(0.05);
        layout.set_left(1, 0.99);
        layout.set_left(5, 0.3);
        assert_eq!(layout.shares().top, MIN_SHARE);
        assert_eq!(layout.shares().left, [0.5, 1. - MIN_SHARE]);
        layout.set_top(f32::NAN);
        assert_eq!(layout.shares().top, 0.5);
    }

    #[test]
    fn the_file_round_trips() {
        let mut layout = four();
        layout.focus_pane(2);
        layout.set_top(0.6);
        layout.set_left(0, 0.3);
        let back = Layout::decode(&layout.encode(), |_| true);
        assert_eq!(back.as_ref().map(sessions), Some(sessions(&layout)));
        let back = back.unwrap_or_default();
        assert_eq!(back.focus(), 2);
        assert_eq!(back.shares(), layout.shares());
    }

    #[test]
    fn a_saved_session_that_is_gone_is_left_out_without_a_failure() {
        let mut layout = four();
        layout.focus_pane(1);
        let bytes = layout.encode();
        let back = Layout::decode(&bytes, |session| session.as_str() != "b");
        let back = back.unwrap_or_default();
        assert_eq!(sessions(&back), vec![Some("a"), Some("c"), Some("d")]);
        // The focused one was gone: the first takes the focus.
        assert_eq!(back.focus(), 0);
        let slots: Vec<u8> = back.panes().iter().map(|pane| pane.slot).collect();
        assert_eq!(slots, vec![0, 1, 2]);
        // None left, or not a layout at all: nothing to restore.
        assert_eq!(Layout::decode(&bytes, |_| false), None);
        assert_eq!(Layout::decode(b"not json", |_| true), None);
        assert_eq!(Layout::decode(br#"{"version":9}"#, |_| true), None);
    }

    #[test]
    fn a_file_with_repeats_or_too_many_panes_is_cut_down() {
        let bytes = br#"{"version":1,"panes":["a","a",null,"b","c","d","e"],"focus":9,"top":3.0,"left":[0.5,-1.0]}"#;
        let back = Layout::decode(bytes, |_| true).unwrap_or_default();
        assert_eq!(
            sessions(&back),
            vec![Some("a"), Some("b"), Some("c"), Some("d")]
        );
        assert_eq!(back.focus(), 0);
        assert_eq!(back.shares().top, 1. - MIN_SHARE);
        assert_eq!(back.shares().left[1], MIN_SHARE);
    }

    #[test]
    fn a_gone_session_leaves_its_pane_empty() {
        let mut layout = four();
        assert_eq!(layout.forget(&id("c")), Some(2));
        assert_eq!(sessions(&layout)[2], None);
        assert_eq!(layout.forget(&id("zz")), None);
    }
}
