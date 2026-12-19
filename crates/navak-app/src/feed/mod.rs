//! The feed of one session, without any drawing.
//!
//! [`Feed`] takes transcript pages and live events (`docs/ipc.md`, «Лента
//! сессии») and keeps the rows a virtual list shows: what the user sent, the
//! agent's answer text, its reasoning, one card per tool call with its
//! result, the end of each turn, compaction markers and blocks this build
//! does not know. The joining rules (catch-up, stale events, replacing an
//! item by key, `gap`) are [`FeedState`]'s; the feed builds rows on top.
//!
//! Rows are cheap: a finished row points at the item it came from and the
//! view borrows the text through [`Feed::entry`]. Nothing derived (parsed
//! markdown, layout, highlighted code, pictures) lives here; the view keeps
//! that only for the rows [`Feed::residency`] names.
//!
//! Every change only marks rows. Once per frame the view calls
//! [`Feed::take_changes`] and gets what to splice and what to repaint since
//! the last call, so a burst of text pieces between two frames costs one
//! repaint of one row.
//!
//! How rows are built. A finished item gives rows in its order; a
//! `tool_result` joins the card of its call wherever the call is (even on a
//! page loaded later), and stands alone only while its call is not loaded.
//! Streaming pieces grow a live row at the end, and the finished message
//! takes that row over in place, keeping its [`EntryId`]. Events of a
//! sub-agent only count steps on the card of the call that started it.
//! Pieces never finished by a message are dropped when the turn ends: the
//! transcript does not have them either. Adding a page on top, a reload and
//! anything unusual (a call after its result) rebuild the rows from the
//! items; ids, expansion and anchors survive because ids are kept by key.

mod entry;
mod follow;
mod runs;
mod summary;
pub mod tasks;
#[cfg(test)]
pub(crate) mod tests;
pub mod turn_summary;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use navak_core::event::{AgentEvent, ContentBlock, FeedItem};
use navak_core::model::Timestamp;
use navak_ipc::{Applied, FeedState, Resumed, StreamPosition, TranscriptPage};

pub use crate::sessions::{ListDiff, Splice};
pub use entry::{EntryId, EntryKey, EntryView, ItemKind, Node, NodeRole, ToolCard, ToolOutcome};
pub use follow::{Anchor, Follow, FollowInput, FollowOutput, Scroll, run, transition};
pub use runs::{Activity, Fold, work_kind};
pub use summary::{Detail, SUBJECT_CHARS, ToolKind, ToolSummary, summarize, summarize_by_kind};

use entry::{BlockRef, Body, Card, Entry, LiveCall, Source};

/// Rows around the visible ones that keep their heavy state, at least.
pub const WARM_MARGIN: usize = 10;
/// Ask for an older page when the first visible row is closer to the start
/// than this.
pub const LOAD_OLDER_WITHIN: usize = 40;

const NOWHERE: u32 = u32::MAX;
/// Touched rows remembered between two takes of changes, at most.
const DIRTY_LIMIT: usize = 4096;

/// What changed since the view last asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Splices for the virtual list and rows to repaint in place.
    pub diff: ListDiff,
    /// Rows added at the very start (a page of history).
    pub prepended: usize,
    /// Rows added anywhere else, as a net count.
    pub inserted: usize,
}

impl Changes {
    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        self.diff.is_empty()
    }

    /// What the change means for the reading position. `len` is the
    /// number of rows now; `first_visible` the row at the top of the view
    /// now ([`Feed::locate`] of the anchor), `None` while following.
    pub fn follow_inputs(&self, len: usize, first_visible: Option<usize>) -> Vec<FollowInput> {
        let mut inputs = Vec::new();
        if self.prepended > 0 {
            inputs.push(FollowInput::Prepended);
        }
        if self.inserted > 0 {
            inputs.push(FollowInput::Appended {
                count: self.inserted,
            });
        } else if len > 0 && self.diff.updated.last() == Some(&(len - 1)) {
            inputs.push(FollowInput::TailGrew);
        }
        if self.prepended == 0
            && let Some(first) = first_visible
            && self.diff.updated.first().is_some_and(|&row| row < first)
        {
            inputs.push(FollowInput::ResizedAbove);
        }
        inputs
    }
}

/// Which rows the view should keep heavy state for, and whether to load
/// history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Residency {
    /// Build heavy state (parsed markdown, layout) for these rows.
    pub warm: Range<usize>,
    /// Drop heavy state of rows outside these. Wider than `warm`, so a row
    /// scrolled just out of view is not rebuilt when it comes back.
    pub keep: Range<usize>,
    /// The view is near the start and an older page exists: call
    /// [`Feed::begin_older`].
    pub load_older: bool,
}

/// The rows of one session's feed. See the module documentation.
#[derive(Default)]
pub struct Feed {
    state: FeedState,
    /// Ordinal of `state.items()[0]`. Pages on top lower it, so an ordinal
    /// names the same item for as long as the feed is not reloaded.
    base: i64,
    entries: Vec<Entry>,
    /// `entries[..finished]` come from items; the rest stream.
    finished: usize,
    ids: Ids,
    after: AfterState,
    next_live: u64,
    expanded: HashMap<EntryId, bool>,
    /// Runs of work the reader opened, by their first row (`runs`).
    open_runs: HashSet<EntryId>,
    /// Rows and revisions as the view last took them.
    shown: Vec<(EntryId, u32)>,
    loading_older: bool,
}

impl Feed {
    /// An empty feed, before the first page.
    pub fn new() -> Self {
        Self::default()
    }

    /// Shows the newest transcript page: on first opening and when the
    /// engine reported a `gap`. Expansion and ids of rows seen before are
    /// kept.
    pub fn open(&mut self, page: TranscriptPage) {
        self.state = FeedState::from_page(page);
        self.base = 0;
        self.loading_older = false;
        self.rebuild(false);
    }

    /// Shows the newest page again after a gap, keeping the history above
    /// it: when the page reaches back to an item already shown, the rows
    /// before that item stay, with their cursor, and the page replaces the
    /// rest. Returns `false` when the page shares nothing with the feed;
    /// then it replaces the whole feed, as [`Feed::open`] does.
    pub fn reopen(&mut self, page: TranscriptPage) -> bool {
        let old = self.state.items();
        let joint = page.items.iter().find_map(|item| {
            let key = item.event.item_key()?;
            old.iter()
                .position(|known| known.event.item_key().as_deref() == Some(key.as_str()))
        });
        let Some(joint) = joint else {
            self.open(page);
            return false;
        };
        let above = TranscriptPage {
            items: old[..joint].to_vec(),
            next_cursor: self.state.older_cursor().map(str::to_owned),
            live: None,
        };
        let mut state = FeedState::from_page(page);
        state.prepend_page(above);
        self.state = state;
        // The kept rows keep their ordinals, so nothing above the joint
        // moves; an older page asked for before the reload is stale.
        self.loading_older = false;
        self.rebuild(false);
        true
    }

    /// Keys of the newest items shown, newest first, at most `limit`: what
    /// a reload reads back to so it can join the history above.
    pub fn newest_keys(&self, limit: usize) -> Vec<String> {
        self.state
            .items()
            .iter()
            .rev()
            .filter_map(|item| item.event.item_key())
            .take(limit)
            .collect()
    }

    /// Adds an older page on top.
    pub fn prepend(&mut self, page: TranscriptPage) {
        let before = self.state.items().len();
        self.state.prepend_page(page);
        let added = self.state.items().len().saturating_sub(before);
        self.base -= to_i64(added);
        self.loading_older = false;
        self.rebuild(true);
    }

    /// Applies one live event (`seq` and `at` as `session.event` carried
    /// them).
    pub fn apply(&mut self, seq: Option<u64>, at: Option<Timestamp>, event: AgentEvent) -> Applied {
        let streaming = match &event {
            AgentEvent::TextDelta {
                parent_tool_use_id: None,
                ..
            }
            | AgentEvent::ThinkingDelta {
                parent_tool_use_id: None,
                ..
            }
            | AgentEvent::ToolCallStarted {
                parent_tool_use_id: None,
                ..
            }
            | AgentEvent::ToolInputDelta {
                parent_tool_use_id: None,
                ..
            } => Some(event.clone()),
            _ => None,
        };
        let key = event.item_key();
        let applied = self.state.apply(seq, at, event);
        match applied {
            Applied::Stale => {}
            Applied::Passing => {
                if let Some(event) = streaming {
                    self.stream(event);
                }
            }
            Applied::Added => self.added(),
            Applied::Replaced => self.replaced(key.as_deref()),
        }
        applied
    }

    /// Takes the answer of `events.resume`: `false` when the engine lost
    /// events and the newest page must be read again and given to
    /// [`Feed::open`].
    pub fn resumed(&mut self, resumed: &Resumed) -> bool {
        self.state.resumed(resumed)
    }

    /// Whether a live event skipped a number: the engine lost events, so
    /// the newest page must be read again and given to [`Feed::open`].
    pub fn needs_reload(&self) -> bool {
        self.state.needs_reload()
    }

    /// When the item behind the row at `index` was recorded (Unix ms), for
    /// rows that come from one item (what the user sent, the end of a turn).
    pub fn time(&self, index: usize) -> Option<Timestamp> {
        match &self.entries.get(index)?.body {
            Body::User(item) | Body::TurnEnd(item) | Body::Compacted(item) => self.item(*item)?.at,
            _ => None,
        }
    }

    /// The last live event the feed covers; resume after it.
    pub fn position(&self) -> Option<&StreamPosition> {
        self.state.position()
    }

    /// Cursor of the next older page; `None` at the start of the transcript.
    pub fn older_cursor(&self) -> Option<&str> {
        self.state.older_cursor()
    }

    /// Marks an older page as requested and gives its cursor; `None` when
    /// one is already on its way or the start is reached.
    pub fn begin_older(&mut self) -> Option<String> {
        if self.loading_older {
            return None;
        }
        let cursor = self.state.older_cursor()?.to_owned();
        self.loading_older = true;
        Some(cursor)
    }

    /// Whether an older page was asked for and has not come yet.
    pub fn is_loading_older(&self) -> bool {
        self.loading_older
    }

    /// The older page could not be read; it may be asked for again.
    pub fn older_failed(&mut self) {
        self.loading_older = false;
    }

    /// Number of rows.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no rows.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Finished items held, and their size as JSON: a rough measure of the
    /// text the feed keeps, for measurements. Walks every item.
    pub fn item_bytes(&self) -> (usize, usize) {
        let items = self.state.items();
        let bytes = items
            .iter()
            .map(|item| serde_json::to_vec(item).map_or(0, |json| json.len()))
            .sum();
        (items.len(), bytes)
    }

    /// The finished items behind the rows, oldest first: what the task
    /// list and the turn digests read.
    pub fn items(&self) -> &[FeedItem] {
        self.state.items()
    }

    /// The position in [`Self::items`] of the `turn_completed` behind the
    /// row at `index`, for rows that end a turn.
    pub fn turn_end_item(&self, index: usize) -> Option<usize> {
        match &self.entries.get(index)?.body {
            Body::TurnEnd(item) => usize::try_from(*item - self.base).ok(),
            _ => None,
        }
    }

    /// The row of the card of tool call `tool_use_id`, when it is loaded.
    pub fn row_of_call(&self, tool_use_id: &str) -> Option<usize> {
        let id = self.ids.get(&EntryKey::Tool(Arc::from(tool_use_id)))?;
        self.index_of(id)
    }

    /// The row at `index`, ready to draw.
    pub fn entry(&self, index: usize) -> Option<EntryView<'_>> {
        let entry = self.entries.get(index)?;
        let unknown = EntryView::Unknown { wire_type: "" };
        Some(match &entry.body {
            Body::User(item) => match self.event(*item) {
                Some(AgentEvent::UserMessage {
                    text,
                    truncated,
                    images,
                    ..
                }) => EntryView::User {
                    text,
                    truncated: *truncated,
                    images,
                },
                _ => unknown,
            },
            Body::Text(source) => EntryView::AgentText {
                text: self.text(source),
                streaming: matches!(source, Source::Live(_)),
            },
            Body::Thinking(source) => EntryView::Thinking {
                text: self.text(source),
                streaming: matches!(source, Source::Live(_)),
            },
            Body::Tool(card) => EntryView::Tool(self.card(entry.id, card)),
            Body::TurnEnd(item) => match self.event(*item) {
                Some(AgentEvent::TurnCompleted(summary)) => EntryView::TurnEnd(summary),
                _ => unknown,
            },
            Body::Compacted(_) => EntryView::Compacted,
            Body::Unknown(block) => match self.block(*block) {
                Some(ContentBlock::Other { wire_type }) => EntryView::Unknown { wire_type },
                _ => unknown,
            },
        })
    }

    /// The revision of row `id`: it changes whenever the row does.
    pub fn revision(&self, id: EntryId) -> u32 {
        self.ids.rev(id)
    }

    /// The id of the row at `index`.
    pub fn id_at(&self, index: usize) -> Option<EntryId> {
        self.entries.get(index).map(|e| e.id)
    }

    /// Where the row with `id` is now.
    pub fn index_of(&self, id: EntryId) -> Option<usize> {
        self.ids.index(id)
    }

    /// The key behind an id.
    pub fn key(&self, id: EntryId) -> Option<&EntryKey> {
        self.ids.keys.get(id.0 as usize)
    }

    /// The id a key has now, if its row was ever shown.
    pub fn id_for(&self, key: &EntryKey) -> Option<EntryId> {
        self.ids.get(key)
    }

    /// The row's turn and its place on the turn's line.
    pub fn node(&self, index: usize) -> Option<Node> {
        self.entries.get(index).map(|e| Node {
            turn: e.turn,
            role: e.role,
        })
    }

    /// Whether the row is expanded. Cards and finished reasoning start
    /// collapsed, a failed call open; reasoning is open while it streams as
    /// the newest step of its turn. What the user chose wins and survives
    /// reloads: a card opened while it ran stays open when it fails.
    pub fn is_expanded(&self, index: usize) -> bool {
        let Some(entry) = self.entries.get(index) else {
            return false;
        };
        if let Some(&open) = self.expanded.get(&entry.id) {
            return open;
        }
        match &entry.body {
            Body::Thinking(Source::Live(_)) => !entry.role.line_below(),
            Body::Tool(card) => self.card(entry.id, card).is_error(),
            _ => false,
        }
    }

    /// Expands or collapses the row at `index`.
    pub fn set_expanded(&mut self, index: usize, open: bool) {
        if let Some(id) = self.id_at(index) {
            self.expanded.insert(id, open);
            self.ids.touch(id);
        }
    }

    /// Flips the row at `index`.
    pub fn toggle(&mut self, index: usize) {
        let open = !self.is_expanded(index);
        self.set_expanded(index, open);
    }

    /// The reading position for the row at `index`, `offset` pixels of it
    /// scrolled above the view.
    pub fn anchor_at(&self, index: usize, offset: f32) -> Option<Anchor> {
        let entry = self.entries.get(index)?;
        let stable = |id: EntryId| self.key(id).is_some_and(EntryKey::is_stable);
        let fallback = if stable(entry.id) {
            None
        } else {
            self.entries[index..]
                .iter()
                .map(|e| e.id)
                .find(|&id| stable(id))
        };
        Some(Anchor {
            entry: entry.id,
            offset,
            fallback,
        })
    }

    /// Where the anchor is now: the row and the offset inside it.
    pub fn locate(&self, anchor: &Anchor) -> Option<(usize, f32)> {
        if let Some(index) = self.ids.index(anchor.entry) {
            return Some((index, anchor.offset));
        }
        anchor
            .fallback
            .and_then(|id| self.ids.index(id))
            .map(|index| (index, 0.0))
    }

    /// Which rows deserve heavy state when `visible` rows are on screen.
    pub fn residency(&self, visible: Range<usize>) -> Residency {
        let len = self.entries.len();
        let end = visible.end.min(len);
        let start = visible.start.min(end);
        let margin = (end - start).max(WARM_MARGIN);
        Residency {
            warm: start.saturating_sub(margin)..end.saturating_add(margin).min(len),
            keep: start.saturating_sub(3 * margin)..end.saturating_add(3 * margin).min(len),
            load_older: start < LOAD_OLDER_WITHIN
                && !self.loading_older
                && self.state.older_cursor().is_some(),
        }
    }

    /// Whether [`Feed::take_changes`] has anything to give.
    pub fn has_changes(&self) -> bool {
        self.ids.touched
    }

    /// The row the view's list has at `index`: the rows as the last
    /// [`Feed::take_changes`] gave them, which the model may have moved on
    /// from since.
    pub fn shown_id(&self, index: usize) -> Option<EntryId> {
        self.shown.get(index).map(|&(id, _)| id)
    }

    /// The reading position for the row the view's list has at `index`
    /// ([`Feed::shown_id`]), `offset` pixels of it above the view. A row
    /// the model dropped since gives way to the next shown row still here.
    pub fn shown_anchor_at(&self, index: usize, offset: f32) -> Option<Anchor> {
        let id = self.shown_id(index)?;
        if let Some(now) = self.ids.index(id) {
            return self.anchor_at(now, offset);
        }
        let next = self.shown[index..]
            .iter()
            .find_map(|&(id, _)| self.ids.index(id))?;
        self.anchor_at(next, 0.)
    }

    /// What changed since the last call, for the view to apply at once.
    ///
    /// When no row was added, removed or moved (a streamed piece, a card
    /// opened), only the touched rows are visited: a frame of streaming
    /// costs the same on ten rows and on fifty thousand.
    pub fn take_changes(&mut self) -> Changes {
        if !self.ids.touched {
            return Changes::default();
        }
        self.ids.touched = false;
        let dirty = std::mem::take(&mut self.ids.dirty);
        if !std::mem::take(&mut self.ids.moved) && self.shown.len() == self.entries.len() {
            let mut updated: Vec<usize> = dirty
                .into_iter()
                .filter_map(|id| self.ids.index(id))
                .collect();
            updated.sort_unstable();
            updated.dedup();
            let entries = &self.entries;
            if updated
                .iter()
                .all(|&row| self.shown.get(row).is_some_and(|s| s.0 == entries[row].id))
            {
                updated.retain(|&row| {
                    let rev = self.ids.rev(self.entries[row].id);
                    match self.shown.get_mut(row) {
                        Some(shown) if shown.1 != rev => {
                            shown.1 = rev;
                            true
                        }
                        _ => false,
                    }
                });
                return Changes {
                    diff: ListDiff {
                        splices: Vec::new(),
                        updated,
                    },
                    prepended: 0,
                    inserted: 0,
                };
            }
        }
        let now: Vec<(EntryId, u32)> = self
            .entries
            .iter()
            .map(|e| (e.id, self.ids.rev(e.id)))
            .collect();
        let diff = crate::sessions::diff(
            &self.shown,
            &now,
            self.ids.keys.len(),
            |row| row.0.0 as usize,
            |old, new| old.1 != new.1,
        );
        let (mut prepended, mut inserted) = (0, 0);
        // The first rows of a feed are an opening, neither history nor news.
        let opening = self.shown.is_empty();
        for splice in diff.splices.iter().filter(|_| !opening) {
            let grown = splice.new.len().saturating_sub(splice.old.len());
            if splice.old.start == 0 && splice.new.start == 0 {
                prepended += grown;
            } else {
                inserted += grown;
            }
        }
        self.shown = now;
        Changes {
            diff,
            prepended,
            inserted,
        }
    }

    fn event(&self, item: i64) -> Option<&AgentEvent> {
        self.item(item).map(|i| &i.event)
    }

    fn item(&self, item: i64) -> Option<&FeedItem> {
        let index = usize::try_from(item - self.base).ok()?;
        self.state.items().get(index)
    }

    fn block(&self, at: BlockRef) -> Option<&ContentBlock> {
        match self.event(at.item)? {
            AgentEvent::AssistantMessage { blocks, .. } => blocks.get(usize::from(at.block)),
            _ => None,
        }
    }

    fn text<'a>(&'a self, source: &'a Source) -> &'a str {
        match source {
            Source::Live(text) => text,
            Source::Final(at) => match self.block(*at) {
                Some(ContentBlock::Text { text } | ContentBlock::Thinking { text }) => text,
                _ => "",
            },
        }
    }

    fn card<'a>(&'a self, id: EntryId, card: &'a Card) -> ToolCard<'a> {
        let call = card.call.and_then(|at| match self.block(at) {
            Some(ContentBlock::ToolUse {
                name,
                input,
                tool_kind,
                canonical,
                ..
            }) => Some((name.as_str(), input, *tool_kind, canonical.as_deref())),
            _ => None,
        });
        let live = card.live.as_deref();
        let result = card.result.and_then(|item| match self.event(item) {
            Some(AgentEvent::ToolResult {
                content,
                is_error,
                truncated,
                images,
                tool_kind,
                ..
            }) => Some((
                ToolOutcome {
                    content,
                    is_error: *is_error,
                    truncated: *truncated,
                    images,
                },
                *tool_kind,
            )),
            _ => None,
        });
        let tool_id = match self.key(id) {
            Some(EntryKey::Tool(tool)) => tool.as_ref(),
            _ => "",
        };
        // The finished call knows its kind best; the streaming call and
        // (Codex) the result carry it too, so a card whose call is on an
        // older page still has one.
        let kind = call
            .and_then(|(_, _, kind, _)| kind)
            .or(live.and_then(|live| live.kind))
            .or(result.as_ref().and_then(|(_, kind)| *kind));
        let canonical = call
            .and_then(|(_, _, _, canonical)| canonical)
            .or(live.and_then(|live| live.canonical.as_deref()));
        ToolCard {
            id: tool_id,
            name: call
                .map(|(name, ..)| name)
                .or(live.map(|live| live.name.as_str())),
            kind,
            canonical,
            input: call.map(|(_, input, ..)| input),
            partial_input: live.map(|live| live.input.as_str()),
            result: result.map(|(outcome, _)| outcome),
            sub_steps: card.steps,
            streaming: card.call.is_none() && card.live.is_some() && card.result.is_none(),
            duration_ms: card
                .call
                .and_then(|call| self.item(call.item)?.at)
                .zip(card.result.and_then(|result| self.item(result)?.at))
                .map(|(start, end)| end - start)
                .filter(|&ms| ms > 0),
        }
    }

    /// Builds every row again from the items; live rows stay when
    /// `keep_live` and no finished row took their key.
    fn rebuild(&mut self, keep_live: bool) {
        let old = std::mem::take(&mut self.entries);
        let (mut fresh, after) = fold(self.state.items(), self.base, &mut self.ids);
        self.after = after;
        self.finished = fresh.len();
        let live: Vec<&Entry> = old.iter().filter(|e| e.body.is_live()).collect();
        if !live.is_empty() {
            let live_ids: HashSet<EntryId> = live.iter().map(|e| e.id).collect();
            let taken: HashSet<EntryId> = fresh
                .iter()
                .map(|e| e.id)
                .filter(|id| live_ids.contains(id))
                .collect();
            for entry in live {
                if taken.contains(&entry.id) {
                    continue;
                }
                if keep_live {
                    fresh.push(entry.clone());
                } else {
                    self.ids.forget(entry.id);
                }
            }
        }
        link(&mut fresh, 0, true, |_| {});
        for entry in &fresh {
            let before = self.ids.index(entry.id).and_then(|i| old.get(i));
            if before != Some(entry) {
                self.ids.touch(entry.id);
            }
        }
        for entry in &old {
            self.ids.set_index(entry.id, None);
        }
        self.entries = fresh;
        self.reindex(0);
        self.ids.touched = true;
        self.ids.moved = true;
    }

    /// The newest item was added by the joining rules.
    fn added(&mut self) {
        let Some(last) = self.state.items().last() else {
            return;
        };
        let ord = self.base + to_i64(self.state.items().len() - 1);
        let closes = matches!(last.event, AgentEvent::TurnCompleted(_));
        let mut found = Vec::new();
        pieces(ord, &last.event, |piece| found.push(piece));
        if closes {
            self.drop_live();
        }
        for piece in found {
            if !self.add_piece(piece) {
                self.rebuild(true);
                return;
            }
        }
    }

    /// Adds one piece of the newest item; `false` when only a rebuild gives
    /// the right rows.
    fn add_piece(&mut self, piece: Piece) -> bool {
        match piece {
            Piece::Entry(key, body) => {
                let adopt = match &body {
                    Body::Text(_) => self.first_live(|b| matches!(b, Body::Text(_))),
                    Body::Thinking(_) => self.first_live(|b| matches!(b, Body::Thinking(_))),
                    _ => None,
                };
                self.push_finished(key, body, adopt)
            }
            Piece::Call { tool, call } => {
                let key = EntryKey::Tool(tool);
                match self.ids.get(&key).and_then(|id| self.ids.index(id)) {
                    Some(at) if at >= self.finished => {
                        let steps = self.steps_at(at);
                        let card = Card {
                            call: Some(call),
                            live: None,
                            result: None,
                            steps,
                        };
                        self.push_finished(Some(key), Body::Tool(card), Some(at))
                    }
                    Some(_) => false,
                    None => {
                        let card = Card {
                            call: Some(call),
                            live: None,
                            result: None,
                            steps: 0,
                        };
                        self.push_finished(Some(key), Body::Tool(card), None)
                    }
                }
            }
            Piece::Result { tool, item } => {
                let key = EntryKey::Tool(tool);
                match self.ids.get(&key).and_then(|id| self.ids.index(id)) {
                    Some(at) if at < self.finished => {
                        let entry = &mut self.entries[at];
                        let Body::Tool(card) = &mut entry.body else {
                            return false;
                        };
                        if card.call.is_none() || card.result.is_some() {
                            return false;
                        }
                        card.result = Some(item);
                        self.ids.touch(entry.id);
                        true
                    }
                    adopt => {
                        let card = Card {
                            call: None,
                            live: None,
                            result: Some(item),
                            steps: adopt.map_or(0, |at| self.steps_at(at)),
                        };
                        self.push_finished(Some(key), Body::Tool(card), adopt)
                    }
                }
            }
            Piece::Steps { parent, count } => {
                let key = EntryKey::Tool(parent);
                if let Some(at) = self.ids.get(&key).and_then(|id| self.ids.index(id)) {
                    let entry = &mut self.entries[at];
                    if let Body::Tool(card) = &mut entry.body {
                        card.steps = card.steps.saturating_add(count);
                        self.ids.touch(entry.id);
                    }
                }
                true
            }
        }
    }

    fn steps_at(&self, at: usize) -> u32 {
        match self.entries.get(at).map(|e| &e.body) {
            Some(Body::Tool(card)) => card.steps,
            _ => 0,
        }
    }

    fn first_live(&self, kind: impl Fn(&Body) -> bool) -> Option<usize> {
        self.entries[self.finished..]
            .iter()
            .position(|e| e.body.is_live() && kind(&e.body))
            .map(|at| at + self.finished)
    }

    /// Puts a finished row after the finished ones, taking over the live
    /// row at `adopt` (and its id) when given.
    fn push_finished(&mut self, key: Option<EntryKey>, body: Body, adopt: Option<usize>) -> bool {
        let key = self.after.next_key(key);
        let id = match adopt {
            Some(at) => {
                let id = self.entries[at].id;
                if self.ids.get(&key).is_some_and(|other| other != id) {
                    return false;
                }
                self.ids.rekey(id, key.clone());
                self.entries.remove(at);
                id
            }
            None => {
                let id = self.ids.intern(key.clone());
                if self.ids.index(id).is_some() {
                    return false;
                }
                id
            }
        };
        self.after.advance(&key, id);
        let at = self.finished;
        self.entries.insert(at, new_entry(id, body));
        self.finished += 1;
        self.ids.touch(id);
        let from = adopt.map_or(at, |was| was.min(at));
        self.reindex(from);
        self.relink(from);
        true
    }

    fn push_live(&mut self, key: EntryKey, body: Body) {
        let id = self.ids.intern(key);
        self.entries.push(new_entry(id, body));
        self.ids.touch(id);
        let at = self.entries.len() - 1;
        self.reindex(at);
        self.relink(at);
    }

    /// Drops streaming rows no message finished.
    fn drop_live(&mut self) {
        if self.entries.len() <= self.finished {
            return;
        }
        for entry in self.entries.drain(self.finished..) {
            self.ids.forget(entry.id);
        }
        self.ids.touched = true;
        self.ids.moved = true;
        self.relink(self.finished);
    }

    fn stream(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::TextDelta { text, .. } => self.grow(text, false),
            AgentEvent::ThinkingDelta { text, .. } => self.grow(text, true),
            AgentEvent::ToolCallStarted {
                id,
                name,
                tool_kind,
                canonical,
                ..
            } => {
                let key = EntryKey::Tool(Arc::from(id));
                if self
                    .ids
                    .get(&key)
                    .is_some_and(|id| self.ids.index(id).is_some())
                {
                    return;
                }
                let card = Card {
                    call: None,
                    live: Some(Box::new(LiveCall {
                        name,
                        input: String::new(),
                        kind: tool_kind,
                        canonical,
                    })),
                    result: None,
                    steps: 0,
                };
                self.push_live(key, Body::Tool(card));
            }
            AgentEvent::ToolInputDelta { partial_json, .. } => {
                let finished = self.finished;
                let live = self.entries[finished..]
                    .iter_mut()
                    .rev()
                    .find(|e| e.body.is_live() && matches!(e.body, Body::Tool(_)));
                if let Some(entry) = live
                    && let Body::Tool(Card {
                        live: Some(call), ..
                    }) = &mut entry.body
                {
                    call.input.push_str(&partial_json);
                    self.ids.touch(entry.id);
                }
            }
            _ => {}
        }
    }

    /// Appends streamed text to the live row of its kind at the end, or
    /// starts one.
    fn grow(&mut self, text: String, thinking: bool) {
        let finished = self.finished;
        if let Some(entry) = self.entries[finished..].last_mut() {
            let live = match &mut entry.body {
                Body::Text(Source::Live(live)) if !thinking => Some(live),
                Body::Thinking(Source::Live(live)) if thinking => Some(live),
                _ => None,
            };
            if let Some(live) = live {
                live.push_str(&text);
                self.ids.touch(entry.id);
                return;
            }
        }
        let key = EntryKey::Live(self.next_live);
        self.next_live += 1;
        let source = Source::Live(text);
        let body = if thinking {
            Body::Thinking(source)
        } else {
            Body::Text(source)
        };
        self.push_live(key, body);
    }

    /// The item with `key` was replaced in place by the joining rules.
    fn replaced(&mut self, key: Option<&str>) {
        let found = key.and_then(|key| {
            let index = self
                .state
                .items()
                .iter()
                .rposition(|item| has_key(&item.event, key))?;
            Some((index, &self.state.items()[index].event))
        });
        let Some((index, event)) = found else {
            self.rebuild(true);
            return;
        };
        let ord = self.base + to_i64(index);
        let mut targets = Vec::new();
        let mut whole = true;
        pieces(ord, event, |piece| {
            let target = match piece {
                Piece::Entry(Some(key), body) => Some((key, Some(body))),
                Piece::Entry(None, _) => None,
                Piece::Call { tool, .. } | Piece::Result { tool, .. } => {
                    Some((EntryKey::Tool(tool), None))
                }
                Piece::Steps { .. } => return,
            };
            match target {
                Some(target) => targets.push(target),
                None => whole = false,
            }
        });
        if let AgentEvent::AssistantMessage {
            id: Some(id),
            blocks,
            ..
        } = event
        {
            // A block fewer than before leaves a row pointing past the end.
            let next = EntryKey::Item {
                kind: ItemKind::Message,
                id: Arc::from(id.as_str()),
                block: block_index(blocks.len()),
            };
            whole &= self
                .ids
                .get(&next)
                .and_then(|id| self.ids.index(id))
                .is_none();
        }
        let mut touched = Vec::new();
        for (key, body) in targets {
            let entry = self
                .ids
                .get(&key)
                .and_then(|id| self.ids.index(id))
                .and_then(|at| self.entries.get(at));
            match (entry, body) {
                (Some(entry), Some(body)) if entry.body == body => touched.push(entry.id),
                (Some(entry), None) if refers_to(&entry.body, ord) => touched.push(entry.id),
                _ => whole = false,
            }
        }
        if !whole {
            self.rebuild(true);
            return;
        }
        for id in touched {
            self.ids.touch(id);
        }
    }

    fn reindex(&mut self, from: usize) {
        for (at, entry) in self.entries.iter().enumerate().skip(from) {
            self.ids.set_index(entry.id, Some(at));
        }
    }

    fn relink(&mut self, from: usize) {
        let ids = &mut self.ids;
        link(&mut self.entries, from, false, |id| ids.touch(id));
    }
}

fn new_entry(id: EntryId, body: Body) -> Entry {
    Entry {
        id,
        body,
        turn: id,
        role: NodeRole::Only,
    }
}

/// Whether a card's call or result is the item with ordinal `ord`.
fn refers_to(body: &Body, ord: i64) -> bool {
    match body {
        Body::Tool(card) => card.call.is_some_and(|c| c.item == ord) || card.result == Some(ord),
        _ => false,
    }
}

/// Whether `event` has the item key `key`, without building the key.
fn has_key(event: &AgentEvent, key: &str) -> bool {
    match event {
        AgentEvent::UserMessage { id: Some(id), .. }
        | AgentEvent::AssistantMessage { id: Some(id), .. } => key.strip_prefix("m:") == Some(id),
        AgentEvent::ToolResult { tool_use_id, .. } => key.strip_prefix("r:") == Some(tool_use_id),
        AgentEvent::TurnCompleted(summary) => summary
            .id
            .as_deref()
            .is_some_and(|id| key.strip_prefix("t:") == Some(id)),
        _ => false,
    }
}

fn to_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn block_index(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

/// Ids by key, and per id the key, the revision and the row index.
#[derive(Default)]
struct Ids {
    map: HashMap<EntryKey, EntryId>,
    keys: Vec<EntryKey>,
    revs: Vec<u32>,
    rows: Vec<u32>,
    /// A revision or the row list changed since the view last took them.
    touched: bool,
    /// Rows touched since then; may repeat.
    dirty: Vec<EntryId>,
    /// A row was placed, moved or removed since then: the list needs the
    /// full comparison, not just the touched rows.
    moved: bool,
}

impl Ids {
    fn intern(&mut self, key: EntryKey) -> EntryId {
        if let Some(&id) = self.map.get(&key) {
            return id;
        }
        let id = EntryId(u32::try_from(self.keys.len()).unwrap_or(u32::MAX));
        self.map.insert(key.clone(), id);
        self.keys.push(key);
        self.revs.push(0);
        self.rows.push(NOWHERE);
        id
    }

    fn get(&self, key: &EntryKey) -> Option<EntryId> {
        self.map.get(key).copied()
    }

    fn rekey(&mut self, id: EntryId, key: EntryKey) {
        if let Some(slot) = self.keys.get_mut(id.0 as usize) {
            let old = std::mem::replace(slot, key.clone());
            if self.map.get(&old) == Some(&id) {
                self.map.remove(&old);
            }
            self.map.insert(key, id);
        }
    }

    /// A live row that ended without a message: its key may be reused.
    fn forget(&mut self, id: EntryId) {
        if let Some(key) = self.keys.get(id.0 as usize)
            && self.map.get(key) == Some(&id)
        {
            self.map.remove(key);
        }
        self.set_index(id, None);
    }

    fn touch(&mut self, id: EntryId) {
        if let Some(rev) = self.revs.get_mut(id.0 as usize) {
            *rev = rev.wrapping_add(1);
        }
        self.touched = true;
        // A view that has not taken changes for long gets the full
        // comparison instead of an ever longer list.
        if self.dirty.len() >= DIRTY_LIMIT {
            self.dirty.clear();
            self.moved = true;
        } else {
            self.dirty.push(id);
        }
    }

    fn rev(&self, id: EntryId) -> u32 {
        self.revs.get(id.0 as usize).copied().unwrap_or(0)
    }

    fn index(&self, id: EntryId) -> Option<usize> {
        let row = *self.rows.get(id.0 as usize)?;
        (row != NOWHERE).then_some(row as usize)
    }

    fn set_index(&mut self, id: EntryId, at: Option<usize>) {
        if let Some(slot) = self.rows.get_mut(id.0 as usize) {
            let row = at.and_then(|at| u32::try_from(at).ok()).unwrap_or(NOWHERE);
            if *slot != row {
                *slot = row;
                self.moved = true;
                self.touched = true;
            }
        }
    }
}

/// Where the next keyless row hangs: after the last keyed row.
#[derive(Clone, Copy, Debug, Default)]
struct AfterState {
    last: Option<EntryId>,
    nth: u32,
}

impl AfterState {
    fn next_key(&self, key: Option<EntryKey>) -> EntryKey {
        key.unwrap_or(EntryKey::After {
            after: self.last,
            nth: self.nth,
        })
    }

    fn advance(&mut self, key: &EntryKey, id: EntryId) {
        if key.is_stable() {
            self.last = Some(id);
            self.nth = 0;
        } else {
            self.nth = self.nth.saturating_add(1);
        }
    }
}

/// What one item contributes to the rows.
enum Piece {
    /// A row of its own.
    Entry(Option<EntryKey>, Body),
    /// A tool call: a card, which its result joins.
    Call { tool: Arc<str>, call: BlockRef },
    /// A tool result: joins its call's card, or stands alone without one.
    Result { tool: Arc<str>, item: i64 },
    /// Tool calls of a sub-agent, counted on the card that started it.
    Steps { parent: Arc<str>, count: u32 },
}

fn message_key(kind: ItemKind, id: Option<&String>, block: u16) -> Option<EntryKey> {
    id.map(|id| EntryKey::Item {
        kind,
        id: Arc::from(id.as_str()),
        block,
    })
}

fn tool_uses(blocks: &[ContentBlock]) -> u32 {
    let count = blocks
        .iter()
        .filter(|b| matches!(b, ContentBlock::ToolUse { .. }))
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// The pieces of the item with ordinal `ord`, in row order.
fn pieces(ord: i64, event: &AgentEvent, mut out: impl FnMut(Piece)) {
    match event {
        AgentEvent::UserMessage { id, .. } => out(Piece::Entry(
            message_key(ItemKind::Message, id.as_ref(), 0),
            Body::User(ord),
        )),
        AgentEvent::AssistantMessage {
            blocks,
            parent_tool_use_id: None,
            id,
            ..
        } => {
            for (index, block) in blocks.iter().enumerate() {
                let at = BlockRef {
                    item: ord,
                    block: block_index(index),
                };
                let key = || message_key(ItemKind::Message, id.as_ref(), at.block);
                out(match block {
                    ContentBlock::Text { .. } => Piece::Entry(key(), Body::Text(Source::Final(at))),
                    ContentBlock::Thinking { .. } => {
                        Piece::Entry(key(), Body::Thinking(Source::Final(at)))
                    }
                    ContentBlock::ToolUse { id: tool, .. } => Piece::Call {
                        tool: Arc::from(tool.as_str()),
                        call: at,
                    },
                    ContentBlock::Other { .. } => Piece::Entry(key(), Body::Unknown(at)),
                });
            }
        }
        AgentEvent::AssistantMessage {
            blocks,
            parent_tool_use_id: Some(parent),
            ..
        } => {
            let count = tool_uses(blocks);
            if count > 0 {
                out(Piece::Steps {
                    parent: Arc::from(parent.as_str()),
                    count,
                });
            }
        }
        AgentEvent::ToolResult {
            tool_use_id,
            parent_tool_use_id: None,
            ..
        } => out(Piece::Result {
            tool: Arc::from(tool_use_id.as_str()),
            item: ord,
        }),
        AgentEvent::TurnCompleted(summary) => out(Piece::Entry(
            message_key(ItemKind::TurnEnd, summary.id.as_ref(), 0),
            Body::TurnEnd(ord),
        )),
        AgentEvent::ContextCompacted => out(Piece::Entry(None, Body::Compacted(ord))),
        _ => {}
    }
}

/// Every finished row of `items` (the first with ordinal `base`), linked.
fn fold(items: &[FeedItem], base: i64, ids: &mut Ids) -> (Vec<Entry>, AfterState) {
    // Results and sub-agent steps join their call's card wherever the call
    // is, so the rows do not depend on which page brought what first.
    let mut calls: HashSet<&str> = HashSet::new();
    let mut results: HashMap<&str, i64> = HashMap::new();
    let mut steps: HashMap<&str, u32> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        match &item.event {
            AgentEvent::AssistantMessage {
                blocks,
                parent_tool_use_id: None,
                ..
            } => {
                for block in blocks {
                    if let ContentBlock::ToolUse { id, .. } = block {
                        calls.insert(id.as_str());
                    }
                }
            }
            AgentEvent::AssistantMessage {
                blocks,
                parent_tool_use_id: Some(parent),
                ..
            } => {
                let count = tool_uses(blocks);
                if count > 0 {
                    let total = steps.entry(parent.as_str()).or_default();
                    *total = total.saturating_add(count);
                }
            }
            AgentEvent::ToolResult {
                tool_use_id,
                parent_tool_use_id: None,
                ..
            } => {
                results
                    .entry(tool_use_id.as_str())
                    .or_insert(base + to_i64(index));
            }
            _ => {}
        }
    }

    let mut out = Vec::with_capacity(items.len());
    let mut after = AfterState::default();
    let mut placed: HashSet<EntryId> = HashSet::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        pieces(base + to_i64(index), &item.event, |piece| {
            let (key, body) = match piece {
                Piece::Entry(key, body) => (key, body),
                Piece::Call { tool, call } => {
                    let card = Card {
                        call: Some(call),
                        live: None,
                        result: results.get(&*tool).copied(),
                        steps: steps.get(&*tool).copied().unwrap_or(0),
                    };
                    (Some(EntryKey::Tool(tool)), Body::Tool(card))
                }
                Piece::Result { tool, item } => {
                    if calls.contains(&*tool) {
                        return;
                    }
                    let card = Card {
                        call: None,
                        live: None,
                        result: Some(item),
                        steps: steps.get(&*tool).copied().unwrap_or(0),
                    };
                    (Some(EntryKey::Tool(tool)), Body::Tool(card))
                }
                Piece::Steps { .. } => return,
            };
            let key = after.next_key(key);
            let id = ids.intern(key.clone());
            if !placed.insert(id) {
                return;
            }
            after.advance(&key, id);
            out.push(new_entry(id, body));
        });
    }
    link(&mut out, 0, true, |_| {});
    (out, after)
}

/// Sets each row's turn and role from `from` on (and the row before it,
/// whose role depends on its successor), calling `changed` for rows that
/// moved. Unless `full`, stops at the first unchanged row past `from`: rows
/// after it were linked before and depend only on their predecessor.
fn link(entries: &mut [Entry], from: usize, full: bool, mut changed: impl FnMut(EntryId)) {
    let opens = |entries: &[Entry], at: usize| {
        at == 0 || entries[at].body.opens_turn() || entries[at - 1].body.closes_turn()
    };
    for at in from.saturating_sub(1)..entries.len() {
        let starts = opens(entries, at);
        let ends = at + 1 == entries.len() || opens(entries, at + 1);
        let turn = if starts {
            entries[at].id
        } else {
            entries[at - 1].turn
        };
        let role = NodeRole::from_ends(starts, ends);
        let entry = &mut entries[at];
        if entry.turn != turn || entry.role != role {
            entry.turn = turn;
            entry.role = role;
            changed(entry.id);
        } else if !full && at > from {
            break;
        }
    }
}
