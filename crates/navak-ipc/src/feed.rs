//! Joining transcript pages and live events into one feed without gaps or
//! repeats: the engine half ([`merge_live_tail`]) and the client half
//! ([`FeedState`]).
//!
//! The rules, which `docs/ipc.md` states for clients in other languages:
//!
//! 1. The newest transcript page carries `live`, the stream position it
//!    covers: every finished item numbered up to it is in the page, because
//!    the engine takes what it still holds in memory first, then reads the
//!    file, and adds the held items the file does not have
//!    ([`newest_page`], [`merge_live_tail`]).
//! 2. The client continues with `events.resume` after that position and
//!    applies events in arrival order, ignoring any numbered at or below the
//!    position it already has.
//! 3. A finished item whose key it already shows replaces it in place: the
//!    file may hold an item whose live event is numbered after the page's
//!    position (Claude Code wrote the file first), and then it arrives twice.
//! 4. After a reconnect the client resumes after the last event it applied;
//!    `gap` means start over at rule 1.
//!
//! The test at the bottom checks the rules against every interleaving of a
//! turn's publishing, file writes, page reads and reconnects.

use std::collections::{HashMap, HashSet};

use navak_core::event::{AgentEvent, FeedItem};
use navak_core::model::Timestamp;

use crate::bus::LiveTail;
use crate::protocol::event::Event;
use crate::protocol::feed::{Resumed, StreamPosition, TranscriptPage};

/// The newest page of a transcript plus the finished items the bus still
/// holds that the file does not show.
///
/// Kept items are matched to the file by [`AgentEvent::item_key`]. A kept
/// item the file lacks goes right before the next kept item the file has, so
/// an item the agent never writes there (Claude Code's `result` record in
/// print mode) stays where the stream put it; kept items after the last
/// match go right after it, since file items past it are newer than
/// anything kept. Kept items before the first match are dropped when
/// that match opens the page: they belong to older pages, which come only
/// from the file. When nothing kept is in the page, times decide (see
/// [`unanchored`]).
pub fn merge_live_tail(file_items: Vec<FeedItem>, tail: &LiveTail) -> Vec<FeedItem> {
    let kept: Vec<FeedItem> = tail.lines.iter().filter_map(|l| decode_line(l)).collect();
    let position: HashMap<String, usize> = file_items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| item.event.item_key().map(|key| (key, i)))
        .collect();
    // Kept items the file lacks, by the file index they go before
    // (`file_items.len()` for the end).
    let mut before: Vec<Vec<FeedItem>> = vec![Vec::new(); file_items.len() + 1];
    let mut pending: Vec<FeedItem> = Vec::new();
    let mut floor = 0;
    let mut matched_any = false;
    for item in kept {
        match item.event.item_key().and_then(|key| position.get(&key)) {
            Some(&at) => {
                // Matches can only move forward; an older match never pulls
                // items behind ones already placed.
                floor = floor.max(at);
                if matched_any || floor > 0 {
                    before[floor].append(&mut pending);
                } else {
                    pending.clear();
                }
                matched_any = true;
            }
            None => pending.push(item),
        }
    }
    // File items after the last match are newer than everything kept: the
    // agent wrote them before publishing, or they came after the snapshot.
    let end = file_items.len();
    if matched_any {
        before[(floor + 1).min(end)].append(&mut pending);
    } else {
        before[end].extend(unanchored(&file_items, pending));
    }
    let mut merged = Vec::with_capacity(end + before.iter().map(Vec::len).sum::<usize>());
    let mut slots = before.into_iter();
    for item in file_items {
        merged.extend(slots.next().into_iter().flatten());
        merged.push(item);
    }
    merged.extend(slots.flatten());
    merged
}

/// The newest transcript page of `session`: what the bus holds, then the
/// file read by `read_file` (items, and the cursor of the older page),
/// joined.
///
/// The bus is read first. Whatever was published before that moment is in
/// the snapshot; whatever comes later is numbered after the page's `live`
/// position and reaches the client through `events.resume`, or as a gap if
/// the bus lets it go. Reading the file first instead loses an item that is
/// published, and released from the bus, while the file is read.
///
/// # Errors
/// Whatever `read_file` returns.
pub fn newest_page<E>(
    bus: &crate::EventBus,
    session: &navak_core::model::SessionId,
    read_file: impl FnOnce() -> Result<(Vec<FeedItem>, Option<String>), E>,
) -> Result<TranscriptPage, E> {
    let tail = bus.live_tail(session);
    let (items, next_cursor) = read_file()?;
    Ok(TranscriptPage {
        items: merge_live_tail(items, &tail),
        next_cursor,
        live: Some(tail.position),
    })
}

/// Kept items when the page holds none of them: those newer than the whole
/// page, to go after it.
///
/// With no shared key only the times can tell a kept item that is not in
/// the file yet from one that is older than the page (the file got newer
/// items another way, such as the CLI resumed in a terminal). The engine
/// stamps kept items and Claude Code stamps the file from the same clock.
/// An item from before the page belongs to older pages, which come only from
/// the file. An item whose time falls inside the page, or that cannot be
/// compared, is left out: a hole until the feed is opened again is better
/// than an item shown in the wrong place.
fn unanchored(file_items: &[FeedItem], kept: Vec<FeedItem>) -> Vec<FeedItem> {
    if file_items.is_empty() {
        return kept;
    }
    let Some(newest) = file_items.iter().filter_map(|item| item.at).max() else {
        return Vec::new();
    };
    kept.into_iter()
        .filter(|item| item.at.is_some_and(|at| at >= newest))
        .collect()
}

fn decode_line(line: &[u8]) -> Option<FeedItem> {
    match serde_json::from_slice::<Event>(line).ok()? {
        Event::SessionEvent { event, seq, at, .. } => Some(FeedItem { at, seq, event }),
        _ => None,
    }
}

/// What [`FeedState::apply`] did with an event.
#[derive(Debug, Clone, PartialEq)]
pub enum Applied {
    /// Numbered at or below the position the feed already covers: dropped.
    Stale,
    /// A finished item appended at the end.
    Added,
    /// A finished item the feed already showed, replaced in place.
    Replaced,
    /// A streaming piece or a marker: the caller shows it; the feed only
    /// moved its position.
    Passing,
}

/// A client's feed of one session: finished items in order and the live
/// position they cover.
#[derive(Debug, Clone, Default)]
pub struct FeedState {
    items: Vec<FeedItem>,
    keys: HashMap<String, usize>,
    position: Option<StreamPosition>,
    /// The start of the transcript was reached.
    complete: bool,
    before: Option<String>,
    /// A live event skipped a number: the engine lost what had it.
    skipped: bool,
}

impl FeedState {
    /// A feed opened from the newest transcript page.
    pub fn from_page(page: TranscriptPage) -> Self {
        let mut state = Self {
            position: page.live.clone(),
            complete: page.next_cursor.is_none(),
            before: page.next_cursor.clone(),
            ..Self::default()
        };
        for item in page.items {
            state.upsert(item);
        }
        state
    }

    /// Adds an older page in front. Items already shown are not repeated.
    pub fn prepend_page(&mut self, page: TranscriptPage) {
        let mut older: Vec<FeedItem> = Vec::with_capacity(page.items.len());
        let mut seen = HashSet::new();
        for item in page.items {
            match item.event.item_key() {
                Some(key) if self.keys.contains_key(&key) || !seen.insert(key.clone()) => {}
                _ => older.push(item),
            }
        }
        older.append(&mut self.items);
        self.items = older;
        self.reindex();
        self.complete = page.next_cursor.is_none();
        self.before = page.next_cursor;
    }

    /// The cursor of the next older page, `None` when the feed starts at the
    /// beginning of the transcript.
    pub fn older_cursor(&self) -> Option<&str> {
        if self.complete {
            None
        } else {
            self.before.as_deref()
        }
    }

    /// Applies one live event (`seq` and `at` as the `session.event` carried them).
    pub fn apply(&mut self, seq: Option<u64>, at: Option<Timestamp>, event: AgentEvent) -> Applied {
        if let (Some(seq), Some(position)) = (seq, self.position.as_mut()) {
            if seq <= position.seq {
                return Applied::Stale;
            }
            // Numbers of one session are consecutive; a missing one was
            // spent on something the engine lost.
            if seq > position.seq + 1 {
                self.skipped = true;
            }
            position.seq = seq;
        }
        if !event.is_feed_item() {
            return Applied::Passing;
        }
        if self.upsert(FeedItem { at, seq, event }) {
            Applied::Replaced
        } else {
            Applied::Added
        }
    }

    /// Takes the answer of `events.resume`: `false` when the feed must be
    /// reloaded from the newest page because the engine lost events.
    pub fn resumed(&mut self, resumed: &Resumed) -> bool {
        if resumed.gap {
            return false;
        }
        if self.position.is_none() {
            self.position = Some(resumed.position.clone());
        }
        true
    }

    /// Whether a live event skipped a number since the feed was opened: the
    /// engine lost events in between (it spends a number on every loss), so
    /// the feed must be reloaded from the newest page, as after a `gap`.
    pub fn needs_reload(&self) -> bool {
        self.skipped
    }

    /// The finished items, oldest first.
    pub fn items(&self) -> &[FeedItem] {
        &self.items
    }

    /// The last live event the feed covers; resume after it.
    pub fn position(&self) -> Option<&StreamPosition> {
        self.position.as_ref()
    }

    /// Returns whether the item replaced one with the same key.
    fn upsert(&mut self, item: FeedItem) -> bool {
        if let Some(key) = item.event.item_key() {
            if let Some(&at) = self.keys.get(&key) {
                self.items[at] = item;
                return true;
            }
            self.keys.insert(key, self.items.len());
        }
        self.items.push(item);
        false
    }

    fn reindex(&mut self) {
        self.keys = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| item.event.item_key().map(|key| (key, i)))
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use navak_core::model::SessionId;
    use tokio::sync::{Notify, mpsc};

    use super::*;
    use crate::bus::{EventBus, ReplayLimits};
    use crate::protocol::event::ServerMessage;

    fn sid() -> SessionId {
        SessionId("s".to_owned())
    }

    fn message(n: usize) -> AgentEvent {
        AgentEvent::UserMessage {
            id: Some(format!("m{n}")),
            text: format!("text {n}"),
            truncated: None,
            images: Vec::new(),
        }
    }

    fn delta(n: usize) -> AgentEvent {
        AgentEvent::TextDelta {
            text: format!("d{n}"),
            parent_tool_use_id: None,
        }
    }

    /// A turn end that only the live stream carries (Claude Code's `result`
    /// in print mode is never written to the transcript).
    fn done(n: usize) -> AgentEvent {
        AgentEvent::TurnCompleted(navak_core::event::TurnSummary {
            outcome: navak_core::event::TurnOutcome::Completed,
            result: None,
            terminal_reason: None,
            duration_ms: 1,
            total_cost_usd: None,
            session_id: Some("agent".to_owned()),
            turn_id: None,
            usage: None,
            duration_api_ms: None,
            num_turns: None,
            id: Some(format!("t{n}")),
        })
    }

    /// Turns as the engine publishes them: a delta, the message, and a turn
    /// end the file never gets. The file is therefore not a prefix of the
    /// stream.
    fn turn(messages: usize) -> Vec<AgentEvent> {
        (0..messages)
            .flat_map(|n| [delta(n), message(n), done(n)])
            .collect()
    }

    fn expected(messages: usize) -> Vec<String> {
        (0..messages)
            .flat_map(|n| [format!("m:m{n}"), format!("t:t{n}")])
            .collect()
    }

    fn keys(items: &[FeedItem]) -> Vec<String> {
        items.iter().filter_map(|i| i.event.item_key()).collect()
    }

    /// When the agent writes message `n` to its file, relative to publishing
    /// it: `-1` one step before, `0` at once, `k` k steps later.
    type Lag = fn(usize) -> isize;

    struct World {
        bus: EventBus,
        events: Vec<AgentEvent>,
        lag: Lag,
        /// The clock when each step began: the agent stamps what it writes
        /// at that step with it, from the clock the bus stamps events with.
        clock: std::cell::RefCell<Vec<Timestamp>>,
    }

    impl World {
        /// Messages in the file once `step` events were published.
        fn file_at(&self, step: usize) -> Vec<FeedItem> {
            let mut written: Vec<(isize, usize)> = Vec::new();
            for (i, event) in self.events.iter().enumerate() {
                if let AgentEvent::UserMessage { id: Some(id), .. } = event {
                    let n: usize = id[1..].parse().unwrap();
                    let when = i as isize + 1 + (self.lag)(n);
                    if when <= step as isize {
                        written.push((when, n));
                    }
                }
            }
            // A file grows in message order whatever the lag.
            written.sort_by_key(|(_, n)| *n);
            let mut prefix = Vec::new();
            let clock = self.clock.borrow();
            for (expect, (when, n)) in written.into_iter().enumerate() {
                if n != expect {
                    break;
                }
                let index = usize::try_from(when.max(0)).unwrap_or(0);
                prefix.push(FeedItem {
                    at: clock.get(index).copied(),
                    seq: None,
                    event: message(n),
                });
            }
            prefix
        }

        fn page_at(&self, step: usize) -> TranscriptPage {
            let read = || Ok::<_, ()>((self.file_at(step), None));
            match newest_page(&self.bus, &sid(), read) {
                Ok(page) => page,
                Err(()) => unreachable!("the model's file never fails"),
            }
        }
    }

    fn connect(bus: &EventBus) -> (crate::bus::Registration, mpsc::Receiver<Arc<[u8]>>) {
        let (tx, rx) = mpsc::channel(100_000);
        (bus.register(tx, Arc::new(Notify::new())), rx)
    }

    fn drain(state: &mut FeedState, rx: &mut mpsc::Receiver<Arc<[u8]>>) {
        while let Ok(line) = rx.try_recv() {
            if let Ok(ServerMessage::Event(Event::SessionEvent { seq, at, event, .. })) =
                ServerMessage::from_json(&line)
            {
                state.apply(seq, at, event);
            }
        }
    }

    /// Runs one scenario: the client opens the feed after `open` events,
    /// loses its connection after `drop_at` (if any), reconnects after
    /// `back_at`, and the turn ends. Returns the keys the client shows.
    fn scenario(
        events: &[AgentEvent],
        lag: Lag,
        limits: ReplayLimits,
        open: usize,
        cut: Option<(usize, usize)>,
    ) -> Vec<String> {
        let world = World {
            bus: EventBus::with_replay_limits(limits),
            events: events.to_vec(),
            lag,
            clock: std::cell::RefCell::new(vec![crate::bus::now_ms()]),
        };
        let publish = |i: usize| {
            world.clock.borrow_mut().push(crate::bus::now_ms());
            world.bus.publish(&Event::SessionEvent {
                session_id: sid(),
                event: world.events[i].clone(),
                seq: None,
                at: None,
            });
        };
        let total = events.len();
        for i in 0..open {
            publish(i);
        }
        let mut state = FeedState::from_page(world.page_at(open));
        let (mut conn, mut rx) = connect(&world.bus);
        let resumed = world
            .bus
            .resume(conn.id(), sid(), state.position())
            .unwrap();
        assert!(state.resumed(&resumed));
        let mut step = open;
        if let Some((drop_at, back_at)) = cut {
            while step < drop_at.min(total) {
                publish(step);
                step += 1;
            }
            drain(&mut state, &mut rx);
            drop(conn);
            drop(rx);
            while step < back_at.min(total) {
                publish(step);
                step += 1;
            }
            (conn, rx) = connect(&world.bus);
            let resumed = world
                .bus
                .resume(conn.id(), sid(), state.position())
                .unwrap();
            if !state.resumed(&resumed) {
                // Rule 4: reload, then continue after the new page.
                state = FeedState::from_page(world.page_at(step));
                let again = world
                    .bus
                    .resume(conn.id(), sid(), state.position())
                    .unwrap();
                assert!(state.resumed(&again));
            }
        }
        while step < total {
            publish(step);
            step += 1;
        }
        drain(&mut state, &mut rx);
        drop(conn);
        keys(state.items())
    }

    fn lags() -> Vec<(&'static str, Lag)> {
        vec![
            ("file first", |_| -1),
            ("same time", |_| 0),
            ("file one step late", |_| 1),
            ("file three steps late", |_| 3),
            ("mixed", |n| [(-1), 0, 2, 5][n % 4]),
        ]
    }

    #[test]
    fn opening_at_any_point_should_show_every_message_once() {
        let events = turn(6);
        let expected = expected(6);
        for (name, lag) in lags() {
            for open in 0..=events.len() {
                let got = scenario(&events, lag, ReplayLimits::default(), open, None);
                assert_eq!(got, expected, "lag {name}, opened after {open} events");
            }
        }
    }

    #[test]
    fn a_reconnect_at_any_point_should_lose_and_repeat_nothing() {
        let events = turn(5);
        let expected = expected(5);
        let total = events.len();
        for (name, lag) in lags() {
            for open in [0, 3, total] {
                for drop_at in open..=total {
                    for back_at in drop_at..=total {
                        let got = scenario(
                            &events,
                            lag,
                            ReplayLimits::default(),
                            open,
                            Some((drop_at, back_at)),
                        );
                        assert_eq!(
                            got, expected,
                            "lag {name}, open {open}, drop {drop_at}, back {back_at}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_reconnect_past_the_kept_events_should_reload_and_still_lose_nothing() {
        let events = turn(5);
        // Turn ends live only in memory; once evicted no page can show them,
        // which `docs/ipc.md` states. Messages must all be there.
        let expected: Vec<String> = (0..5).map(|n| format!("m:m{n}")).collect();
        let messages_only = |keys: Vec<String>| {
            keys.into_iter()
                .filter(|k| k.starts_with("m:"))
                .collect::<Vec<_>>()
        };
        let total = events.len();
        // Three events kept: most reconnects fall outside and must reload. The
        // file must not lag by more than the kept events for a reload to be
        // whole, which is the documented assumption.
        let tiny = ReplayLimits {
            max_events: 3,
            max_bytes: usize::MAX,
        };
        for (name, lag) in lags().into_iter().take(3) {
            for drop_at in 0..=total {
                for back_at in drop_at..=total {
                    let got =
                        messages_only(scenario(&events, lag, tiny, 0, Some((drop_at, back_at))));
                    assert_eq!(got, expected, "lag {name}, drop {drop_at}, back {back_at}");
                }
            }
        }
    }

    #[test]
    fn an_older_page_should_not_repeat_items_already_shown() {
        let item = |n: usize| FeedItem {
            at: None,
            seq: None,
            event: message(n),
        };
        let mut state = FeedState::from_page(TranscriptPage {
            items: vec![item(2), item(3)],
            next_cursor: Some("c".to_owned()),
            live: None,
        });
        state.prepend_page(TranscriptPage {
            items: vec![item(0), item(1), item(2)],
            next_cursor: None,
            live: None,
        });
        assert_eq!(keys(state.items()), ["m:m0", "m:m1", "m:m2", "m:m3"]);
        assert_eq!(state.older_cursor(), None);
    }

    #[test]
    fn live_only_items_before_the_anchor_should_stay() {
        let bus = EventBus::new();
        for event in [message(0), done(0), message(1)] {
            bus.publish(&Event::SessionEvent {
                session_id: sid(),
                event,
                seq: None,
                at: None,
            });
        }
        let file: Vec<FeedItem> = [0, 1]
            .map(|n| FeedItem {
                at: None,
                seq: None,
                event: message(n),
            })
            .into();
        let merged = merge_live_tail(file, &bus.live_tail(&sid()));
        assert_eq!(keys(&merged), ["m:m0", "t:t0", "m:m1"]);
    }

    fn timed(n: usize, at: Timestamp) -> FeedItem {
        FeedItem {
            at: Some(at),
            seq: None,
            event: message(n),
        }
    }

    fn tail_of(events: Vec<AgentEvent>) -> LiveTail {
        let bus = EventBus::new();
        for event in events {
            bus.publish(&Event::SessionEvent {
                session_id: sid(),
                event,
                seq: None,
                at: None,
            });
        }
        bus.live_tail(&sid())
    }

    #[test]
    fn a_kept_item_older_than_a_page_it_shares_nothing_with_should_not_follow_it() {
        // m0 went through the engine; m1 and m2 reached the file another way
        // (the CLI resumed in a terminal) and are newer than anything kept.
        let tail = tail_of(vec![message(0)]);
        let later = crate::bus::now_ms() + 60_000;
        let merged = merge_live_tail(vec![timed(1, later), timed(2, later + 1)], &tail);
        assert_eq!(keys(&merged), ["m:m1", "m:m2"]);
    }

    #[test]
    fn kept_items_newer_than_a_page_they_share_nothing_with_should_follow_it() {
        let earlier = crate::bus::now_ms() - 60_000;
        let tail = tail_of(vec![delta(1), message(1), done(1)]);
        let merged = merge_live_tail(vec![timed(0, earlier)], &tail);
        assert_eq!(keys(&merged), ["m:m0", "m:m1", "t:t1"]);
    }

    #[test]
    fn a_kept_item_that_cannot_be_placed_should_be_left_out_rather_than_misplaced() {
        // Its time falls inside the page, or the page has no times at all.
        let tail = tail_of(vec![message(5)]);
        let now = crate::bus::now_ms();
        let around = merge_live_tail(vec![timed(1, now - 60_000), timed(2, now + 60_000)], &tail);
        let untimed = merge_live_tail(
            vec![FeedItem {
                at: None,
                seq: None,
                event: message(1),
            }],
            &tail,
        );
        assert_eq!(
            (keys(&around), keys(&untimed)),
            (
                vec!["m:m1".to_owned(), "m:m2".to_owned()],
                vec!["m:m1".to_owned()]
            )
        );
    }

    #[test]
    fn a_release_during_the_file_read_should_not_hide_an_item() {
        let bus = EventBus::new();
        let publish = |event: AgentEvent| {
            bus.publish(&Event::SessionEvent {
                session_id: sid(),
                event,
                seq: None,
                at: None,
            });
        };
        publish(message(0));
        // The reader captured the file length with m0 only; meanwhile the
        // agent appends and publishes m1 and its process ends.
        let read = || {
            publish(message(1));
            bus.release_session(&sid(), false);
            Ok::<_, ()>((
                vec![FeedItem {
                    at: None,
                    seq: None,
                    event: message(0),
                }],
                None,
            ))
        };
        let page = newest_page(&bus, &sid(), read).unwrap();
        let mut state = FeedState::from_page(page);
        let (reg, mut rx) = connect(&bus);
        let resumed = bus.resume(reg.id(), sid(), state.position()).unwrap();
        if state.resumed(&resumed) {
            drain(&mut state, &mut rx);
        } else {
            // A gap: the client reloads, and the file has m1 by now.
            let file = || {
                Ok::<_, ()>((
                    [0, 1]
                        .map(|n| FeedItem {
                            at: None,
                            seq: None,
                            event: message(n),
                        })
                        .into(),
                    None,
                ))
            };
            state = FeedState::from_page(newest_page(&bus, &sid(), file).unwrap());
        }
        assert_eq!(keys(state.items()), ["m:m0", "m:m1"]);
    }

    #[test]
    fn a_number_spent_on_a_loss_should_ask_for_a_reload() {
        let bus = EventBus::new();
        let publish = |event: AgentEvent| {
            bus.publish(&Event::SessionEvent {
                session_id: sid(),
                event,
                seq: None,
                at: None,
            });
        };
        publish(message(0));
        let file = || {
            Ok::<_, ()>((
                vec![FeedItem {
                    at: None,
                    seq: None,
                    event: message(0),
                }],
                None,
            ))
        };
        let mut state = FeedState::from_page(newest_page(&bus, &sid(), file).unwrap());
        let (reg, mut rx) = connect(&bus);
        let resumed = bus.resume(reg.id(), sid(), state.position()).unwrap();
        assert!(state.resumed(&resumed));
        publish(message(1));
        drain(&mut state, &mut rx);
        assert!(!state.needs_reload());

        bus.mark_loss(Some(&sid()));
        publish(message(2));
        drain(&mut state, &mut rx);
        assert!(state.needs_reload(), "a skipped number went unnoticed");
    }
}
