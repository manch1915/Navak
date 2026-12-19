//! A measurement of the split window (`navak-app --bench-feed` with
//! `NAVAK_BENCH_PANES=2…4`, `scripts/split-check.ps1 -Bench`), against the
//! stand-in engine with long transcripts streaming into every pane.
//!
//! Once the list is in it opens that many panes beside each other, then,
//! frame by frame and without input:
//!
//! 1. *load*: in each pane in turn (that pane in front), scrolls up a fast
//!    wheel step a frame until the start of its session is in, so every
//!    feed holds its whole history;
//! 2. memory with every feed loaded (`MEMORY loaded`);
//! 3. *stream*: every feed follows its end while the engine streams into
//!    all of them; frame work is recorded;
//! 4. *return*: pane 2 comes to the front and goes back to the place it
//!    was left at (`BENCH split_returned`, memory `MEMORY returned`);
//! 5. *idle*: nothing happens for a while; memory again (`MEMORY idle`),
//!    and the window closes.
//!
//! With `NAVAK_BENCH_KEEP_TOP=1` the panes behind stay scrolled to the
//! start of their history (the worst case for memory: nobody follows the
//! end); without it every feed goes back to its end after loading.
//!
//! Frame *work* runs from the start of the window's render to the end of
//! the update that presents the frame, as in [`crate::scroll_bench`].

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::{App, Entity, Window};

use crate::scroll_bench::stats_line;
use crate::window::MainWindow;

/// Frames before the measurement starts, and between its phases.
const SETTLE_FRAMES: u32 = 60;
/// Pixels per frame: a fast wheel.
const STEP_PX: f32 = 400.;
/// Frames of streaming measured.
const STREAM_FRAMES: u32 = 600;
/// Frames of rest at the end.
const IDLE_FRAMES: u32 = 300;
/// How far down from the start of its history a pane is left
/// (`NAVAK_BENCH_KEEP_TOP=1`).
const LEAVE_PX: f32 = 12_000.;
/// Frames a pane's history may take to load at most.
const LOAD_FRAMES: u32 = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Settle(u32),
    Open,
    Load {
        pane: usize,
        frames: u32,
    },
    /// A pane loaded is scrolled down into its history and left there.
    Leave {
        pane: usize,
        frames: u32,
    },
    Follow(u32),
    Stream(u32),
    Return(u32),
    Idle(u32),
}

struct State {
    panes: usize,
    phase: Phase,
    started: bool,
    frame_start: Option<Instant>,
    stuck: u32,
    last_top: (usize, i64),
    load: Vec<f64>,
    stream: Vec<f64>,
    stream_interval: Vec<f64>,
    last_tick: Option<Instant>,
}

/// The measurement; cheap to clone.
#[derive(Clone)]
pub struct SplitBench(Rc<RefCell<State>>);

impl SplitBench {
    /// A measurement of `NAVAK_BENCH_PANES` panes, when it is 1 to 4 (one
    /// pane is the same measurement without a split, to compare with).
    pub fn from_env() -> Option<Self> {
        let panes: usize = std::env::var("NAVAK_BENCH_PANES").ok()?.parse().ok()?;
        (1..=crate::split::layout::MAX_PANES)
            .contains(&panes)
            .then(|| Self::new(panes))
    }

    /// A measurement of `panes` panes.
    pub fn new(panes: usize) -> Self {
        Self(Rc::new(RefCell::new(State {
            panes,
            phase: Phase::Settle(SETTLE_FRAMES),
            started: false,
            frame_start: None,
            stuck: 0,
            last_top: (usize::MAX, 0),
            load: Vec::new(),
            stream: Vec::new(),
            stream_interval: Vec::new(),
            last_tick: None,
        })))
    }

    /// Call at the top of the window's render: times this frame.
    pub fn frame_begin(&self, cx: &mut App) {
        let recording = {
            let state = self.0.borrow();
            state.started && matches!(state.phase, Phase::Load { .. } | Phase::Stream(_))
        };
        if !recording {
            return;
        }
        self.0.borrow_mut().frame_start = Some(Instant::now());
        let this = self.clone();
        cx.defer(move |_| {
            let mut state = this.0.borrow_mut();
            let Some(start) = state.frame_start.take() else {
                return;
            };
            let ms = start.elapsed().as_secs_f64() * 1000.;
            match state.phase {
                Phase::Load { .. } => state.load.push(ms),
                Phase::Stream(_) => state.stream.push(ms),
                _ => {}
            }
        });
    }

    /// Starts once; later calls do nothing.
    pub fn start(&self, main: Entity<MainWindow>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
            println!("BENCH split panes={}", state.panes);
        }
        self.schedule(main, window);
    }

    fn schedule(&self, main: Entity<MainWindow>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(main, window, cx));
    }

    fn tick(&self, main: Entity<MainWindow>, window: &mut Window, cx: &mut App) {
        main.update(cx, |_, cx| cx.notify());
        let now = Instant::now();
        let phase = {
            let mut state = self.0.borrow_mut();
            let interval = state
                .last_tick
                .map(|last| now.duration_since(last).as_secs_f64() * 1000.);
            state.last_tick = Some(now);
            if let (Some(ms), Phase::Stream(_)) = (interval, state.phase) {
                state.stream_interval.push(ms);
            }
            state.phase
        };
        let wanted = self.0.borrow().panes;
        let next = match phase {
            Phase::Settle(0) => Phase::Open,
            Phase::Settle(n) => Phase::Settle(n - 1),
            Phase::Open => {
                let shown = main
                    .read(cx)
                    .layout()
                    .panes()
                    .iter()
                    .filter(|pane| pane.session.is_some())
                    .count();
                if shown >= wanted {
                    let ids: Vec<String> = main
                        .read(cx)
                        .layout()
                        .panes()
                        .iter()
                        .map(|pane| {
                            pane.session
                                .as_ref()
                                .map_or("-".to_owned(), |id| id.0.clone())
                        })
                        .collect();
                    println!("BENCH split_open sessions={}", ids.join("|"));
                    Phase::Load { pane: 0, frames: 0 }
                } else {
                    let id = {
                        let this = main.read(cx);
                        this.sidebar()
                            .read(cx)
                            .shown_sessions()
                            .into_iter()
                            .map(|summary| summary.id.clone())
                            .find(|id| this.layout().position_of(id).is_none())
                    };
                    match id {
                        Some(id) => {
                            main.update(cx, |this, cx| this.open_beside_for_check(id, window, cx));
                            Phase::Settle(SETTLE_FRAMES)
                        }
                        None => {
                            println!("BENCH split_failed reason=not_enough_sessions");
                            cx.quit();
                            return;
                        }
                    }
                }
            }
            Phase::Load { pane, frames } => self.load(&main, pane, frames, window, cx),
            Phase::Leave { pane, frames } if frames < 5 => Phase::Leave {
                pane,
                frames: frames + 1,
            },
            Phase::Leave { pane, .. } => {
                if let Some(feed) = main.read(cx).panes_in_order().get(pane) {
                    let view = feed.feed.read(cx);
                    let top = view.list_state().logical_scroll_top().item_ix;
                    println!(
                        "BENCH split_left pane={} top_row={top} top_key={}",
                        pane + 1,
                        top_key(view, top)
                    );
                }
                self.after_loaded(&main, pane, window, cx)
            }
            Phase::Follow(0) => {
                print_memory("loaded", &main, cx);
                Phase::Stream(STREAM_FRAMES)
            }
            Phase::Follow(n) => Phase::Follow(n - 1),
            Phase::Stream(0) => {
                print_memory("stream", &main, cx);
                main.update(cx, |this, cx| this.focus_pane(1, window, cx));
                Phase::Return(0)
            }
            Phase::Return(frames) => {
                let feed = main
                    .read(cx)
                    .panes_in_order()
                    .get(1)
                    .map(|pane| pane.feed.clone());
                let back = feed
                    .as_ref()
                    .is_none_or(|feed| !feed.read(cx).is_returning());
                if (back && frames >= SETTLE_FRAMES) || frames >= LOAD_FRAMES {
                    if let Some(feed) = feed {
                        let view = feed.read(cx);
                        let top = view.list_state().logical_scroll_top().item_ix;
                        println!(
                            "BENCH split_returned pane=2 rows={} top_row={top} top_key={} following={} frames={frames}",
                            view.model().feed().len(),
                            top_key(view, top),
                            view.list_state().is_following_tail(),
                        );
                    }
                    print_memory("returned", &main, cx);
                    Phase::Idle(IDLE_FRAMES)
                } else {
                    Phase::Return(frames + 1)
                }
            }
            Phase::Stream(n) => Phase::Stream(n - 1),
            Phase::Idle(0) => {
                print_memory("idle", &main, cx);
                self.report();
                cx.quit();
                return;
            }
            Phase::Idle(n) => Phase::Idle(n - 1),
        };
        self.0.borrow_mut().phase = next;
        self.schedule(main, window);
    }

    /// One frame of loading the history of pane `pane`.
    fn load(
        &self,
        main: &Entity<MainWindow>,
        pane: usize,
        frames: u32,
        window: &mut Window,
        cx: &mut App,
    ) -> Phase {
        if frames == 0 {
            main.update(cx, |this, cx| this.focus_pane(pane, window, cx));
        }
        let Some(feed) = main
            .read(cx)
            .panes_in_order()
            .get(pane)
            .map(|pane| pane.feed.clone())
        else {
            return Phase::Follow(SETTLE_FRAMES);
        };
        let (rows, top, older_left) = feed.update(cx, |view, cx| {
            view.scroll_by(-STEP_PX, cx);
            let top = view.list_state().logical_scroll_top();
            (
                view.model().feed().len(),
                (top.item_ix, (f32::from(top.offset_in_item) * 10.) as i64),
                view.model().feed().older_cursor().is_some(),
            )
        });
        let stuck = {
            let mut state = self.0.borrow_mut();
            if state.last_top == top {
                state.stuck += 1;
            } else {
                state.stuck = 0;
                state.last_top = top;
            }
            state.stuck
        };
        let loaded = !older_left && top.0 == 0 && stuck >= 5;
        if loaded || frames >= LOAD_FRAMES {
            println!(
                "BENCH split_loaded pane={} rows={rows} frames={frames}",
                pane + 1
            );
            self.0.borrow_mut().stuck = 0;
            if keep_top() {
                // Left deep in its history, well away from both ends.
                feed.update(cx, |view, cx| view.scroll_by(LEAVE_PX, cx));
                return Phase::Leave { pane, frames: 0 };
            }
            feed.update(cx, |view, cx| view.jump_to_latest(cx));
            return self.after_loaded(main, pane, window, cx);
        }
        Phase::Load {
            pane,
            frames: frames + 1,
        }
    }

    /// The next pane to load, or the stream once all are.
    fn after_loaded(
        &self,
        main: &Entity<MainWindow>,
        pane: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Phase {
        let wanted = self.0.borrow().panes;
        let keep_top = keep_top();
        {
            if pane + 1 < wanted {
                return Phase::Load {
                    pane: pane + 1,
                    frames: 0,
                };
            }
            if keep_top {
                // The last pane follows the stream in front; the others
                // stay where they were left, deep in their history.
                if let Some(feed) = main
                    .read(cx)
                    .panes_in_order()
                    .get(pane)
                    .map(|p| p.feed.clone())
                {
                    feed.update(cx, |view, cx| view.jump_to_latest(cx));
                }
                return Phase::Follow(SETTLE_FRAMES);
            }
            // Every feed back at its end, following the stream.
            let feeds: Vec<_> = main
                .read(cx)
                .panes_in_order()
                .iter()
                .map(|pane| pane.feed.clone())
                .collect();
            for feed in feeds {
                feed.update(cx, |view, cx| view.jump_to_latest(cx));
            }
            main.update(cx, |this, cx| this.focus_pane(0, window, cx));
            Phase::Follow(SETTLE_FRAMES)
        }
    }

    fn report(&self) {
        let state = self.0.borrow();
        for (name, samples) in [
            ("load_work", &state.load),
            ("stream_work", &state.stream),
            ("stream_interval", &state.stream_interval),
        ] {
            if let Some(line) = stats_line(name, samples) {
                println!("RESULT {line}");
            }
        }
    }
}

/// Whether the panes behind stay at the start of their history
/// (`NAVAK_BENCH_KEEP_TOP=1`).
fn keep_top() -> bool {
    std::env::var("NAVAK_BENCH_KEEP_TOP").is_ok_and(|value| value == "1")
}

fn print_memory(label: &str, main: &Entity<MainWindow>, cx: &App) {
    let rows: Vec<String> = main
        .read(cx)
        .panes_in_order()
        .iter()
        .map(|pane| pane.feed.read(cx).model().feed().len().to_string())
        .collect();
    let rows = rows.join("|");
    for (n, pane) in main.read(cx).panes_in_order().iter().enumerate() {
        println!(
            "OWNERS {label} pane={} {}",
            n + 1,
            pane.feed.read(cx).owners()
        );
    }
    match navak_win::process::snapshot() {
        Ok(snapshot) => match snapshot.get(std::process::id()) {
            Some(process) => println!(
                "MEMORY {label} rows={rows} working_set_mb={:.1} private_mb={:.1}",
                process.working_set_bytes as f64 / 1_048_576.,
                process.private_bytes as f64 / 1_048_576.
            ),
            None => println!("MEMORY {label} unknown"),
        },
        Err(error) => println!("MEMORY {label} error={error}"),
    }
}

/// The key of row `index`: the place to compare after a return, since the
/// row's index depends on how much history is loaded above it.
fn top_key(view: &crate::feed_view::FeedView, index: usize) -> String {
    let feed = view.model().feed();
    feed.id_at(index)
        .and_then(|id| feed.key(id))
        .map(|key| format!("{key:?}").replace(' ', ""))
        .unwrap_or_else(|| "-".to_owned())
}
