//! A measurement of the feed (`navak-app --bench-feed`), against the stand-in
//! engine with a long transcript and a live stream
//! (`scripts/feed-bench.ps1`).
//!
//! Once the feed is open it runs, frame by frame and without input:
//!
//! 1. *history*: scroll up by a fixed step every frame until the start of
//!    the session is in; pages of history load on the way. Frames that
//!    added a page are also counted apart (`page`).
//! 2. *scroll*: scroll down through the whole feed to its end.
//! 3. *steps*: the keyboard cursor from the first row through every tool
//!    card to the last, one jump (`Ctrl+Down`) a frame; then *select*: a
//!    selection of [`SELECT_ROWS`] rows from the top, copied as text from
//!    the model, its time printed as a `BENCH select` line.
//! 4. *passes*: with `NAVAK_BENCH_PASSES=N`, N more trips up to the top and
//!    back down, memory printed at each end, to see that nothing piles up.
//! 5. *stream*: follow the end for a fixed number of frames while the
//!    engine streams an answer.
//! 6. memory with the feed open, then another session is selected and,
//!    after a while, memory again; the window closes.
//!
//! Frame *work* runs from the start of the feed's render to the end of the
//! update that presents the frame, as in [`crate::scroll_bench`].

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::{App, Entity, Window};

use super::FeedView;
use crate::scroll_bench::stats_line;
use crate::sidebar::{SelectNextSession, Sidebar};

mod mask;

/// Frames before the measurement starts.
const SETTLE_FRAMES: u32 = 60;
/// Pixels per frame, both ways: a fast wheel.
const STEP_PX: f32 = 400.;
/// Frames of streaming measured at the end.
const STREAM_FRAMES: u32 = 600;
/// Rows the selection of the *select* phase spans.
pub const SELECT_ROWS: usize = 500;
/// Frames between switching the session and reading memory again.
const SWITCH_FRAMES: u32 = 180;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Settle(u32),
    History,
    Scroll,
    /// Jumping from step to step through the feed.
    Steps,
    /// One frame that selects and copies across many rows.
    Select,
    /// Trips left, going up or down.
    Pass(u32, bool),
    Stream(u32),
    Switched(u32),
}

/// Whether every edit card is opened as it comes (`NAVAK_BENCH_OPEN_EDITS=1`),
/// so the trips draw their diffs.
fn open_edits() -> bool {
    std::env::var("NAVAK_BENCH_OPEN_EDITS").is_ok_and(|v| v == "1")
}

/// Extra trips through the feed, from `NAVAK_BENCH_PASSES`.
fn passes() -> u32 {
    std::env::var("NAVAK_BENCH_PASSES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

#[derive(Default)]
struct Samples {
    work: Vec<f64>,
    interval: Vec<f64>,
}

struct State {
    mask: Option<mask::Scene>,
    phase: Phase,
    started: bool,
    frame_start: Option<Instant>,
    last_tick: Option<Instant>,
    rows_before: usize,
    history: Samples,
    page: Samples,
    scroll: Samples,
    steps: Samples,
    select: Samples,
    passes: Samples,
    stream: Samples,
    /// Frames that added a page, by work.
    page_frame: bool,
    stuck: u32,
    last_top: (usize, i64),
    /// The highest private memory seen in a frame, and who held what then.
    peak: (u64, String),
}

/// The measurement; cheap to clone.
#[derive(Clone)]
pub struct FeedBench(Rc<RefCell<State>>);

impl Default for FeedBench {
    fn default() -> Self {
        Self::new()
    }
}

impl FeedBench {
    /// A measurement waiting for the feed.
    pub fn new() -> Self {
        Self(Rc::new(RefCell::new(State {
            mask: mask::Scene::from_env(),
            phase: Phase::Settle(SETTLE_FRAMES),
            started: false,
            frame_start: None,
            last_tick: None,
            rows_before: 0,
            history: Samples::default(),
            page: Samples::default(),
            scroll: Samples::default(),
            steps: Samples::default(),
            select: Samples::default(),
            passes: Samples::default(),
            stream: Samples::default(),
            page_frame: false,
            stuck: 0,
            last_top: (usize::MAX, 0),
            peak: (0, String::new()),
        })))
    }

    /// Call at the top of the feed's render: times this frame.
    pub fn frame_begin(&self, cx: &mut App) {
        if let Some(scene) = &mut self.0.borrow_mut().mask {
            if scene.take_sample() {
                let start = Instant::now();
                let this = self.clone();
                cx.defer(move |_| {
                    let ms = start.elapsed().as_secs_f64() * 1000.;
                    if let Some(scene) = &mut this.0.borrow_mut().mask {
                        scene.record(ms);
                    }
                });
            }
            return;
        }
        let recording = !matches!(self.0.borrow().phase, Phase::Settle(_) | Phase::Switched(_))
            && self.0.borrow().started;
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
            let page = std::mem::take(&mut state.page_frame);
            match state.phase {
                Phase::History => {
                    state.history.work.push(ms);
                    if page {
                        state.page.work.push(ms);
                    }
                }
                Phase::Scroll => state.scroll.work.push(ms),
                Phase::Steps => state.steps.work.push(ms),
                Phase::Select => state.select.work.push(ms),
                Phase::Pass(..) => state.passes.work.push(ms),
                Phase::Stream(_) => state.stream.work.push(ms),
                Phase::Settle(_) | Phase::Switched(_) => {}
            }
        });
    }

    /// Starts once the feed is open; later calls do nothing.
    /// Called from the feed's render, so it must not read the feed.
    pub fn start(
        &self,
        feed: Entity<FeedView>,
        sidebar: Entity<Sidebar>,
        rows: usize,
        window: &Window,
    ) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        println!("BENCH feed rows={rows}");
        self.schedule(feed, sidebar, window);
    }

    fn schedule(&self, feed: Entity<FeedView>, sidebar: Entity<Sidebar>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(feed, sidebar, window, cx));
    }

    fn tick(
        &self,
        feed: Entity<FeedView>,
        sidebar: Entity<Sidebar>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(scene) = &mut self.0.borrow_mut().mask {
            if scene.tick(&feed, cx) {
                self.schedule(feed, sidebar, window);
            }
            return;
        }
        let now = Instant::now();
        let phase = {
            let mut state = self.0.borrow_mut();
            let interval = state
                .last_tick
                .map(|last| now.duration_since(last).as_secs_f64() * 1000.);
            state.last_tick = Some(now);
            if let Some(ms) = interval {
                match state.phase {
                    Phase::History => state.history.interval.push(ms),
                    Phase::Scroll => state.scroll.interval.push(ms),
                    Phase::Steps => state.steps.interval.push(ms),
                    Phase::Pass(..) => state.passes.interval.push(ms),
                    Phase::Stream(_) => state.stream.interval.push(ms),
                    _ => {}
                }
            }
            state.phase
        };
        let (rows, top, older_left, at_end, moved) = feed.update(cx, |view, cx| {
            let mut moved = false;
            if open_edits() {
                view.open_edit_cards(cx);
            }
            match phase {
                Phase::History | Phase::Pass(_, true) => view.scroll_by(-STEP_PX, cx),
                Phase::Scroll | Phase::Pass(_, false) => view.scroll_by(STEP_PX, cx),
                Phase::Steps => {
                    let before = view.cursor_row();
                    moved = view.jump(super::nav::Jump::NextStep, cx) != before;
                }
                Phase::Select => select_and_copy(view, cx),
                _ => cx.notify(),
            }
            let top = view.list_state().logical_scroll_top();
            (
                view.model().feed().len(),
                (top.item_ix, (f32::from(top.offset_in_item) * 10.) as i64),
                view.model().feed().older_cursor().is_some(),
                view.list_state().is_following_tail(),
                moved,
            )
        });
        self.watch_peak(&feed, phase, cx);
        let next = {
            let mut state = self.0.borrow_mut();
            if rows > state.rows_before && phase == Phase::History {
                state.page_frame = true;
            }
            state.rows_before = rows;
            let stuck = if state.last_top == top {
                state.stuck += 1;
                state.stuck
            } else {
                state.stuck = 0;
                state.last_top = top;
                0
            };
            match phase {
                Phase::Settle(0) => Phase::History,
                Phase::Settle(n) => Phase::Settle(n - 1),
                Phase::History if !older_left && top.0 == 0 && stuck >= 5 => {
                    println!("BENCH history_done rows={rows}");
                    Phase::Scroll
                }
                Phase::History => Phase::History,
                Phase::Scroll if at_end || stuck >= 5 => {
                    print_memory("scrolled", rows);
                    print_owners(&state.peak, &feed, cx);
                    feed.update(cx, |view, cx| view.put_cursor(0, cx));
                    Phase::Steps
                }
                Phase::Scroll => Phase::Scroll,
                // The cursor stops on the last card.
                Phase::Steps if !moved => {
                    let cursor = feed.read(cx).cursor_row();
                    println!("BENCH steps_done cursor={cursor:?}");
                    Phase::Select
                }
                Phase::Steps => Phase::Steps,
                Phase::Select => {
                    feed.update(cx, |view, cx| view.clear_selection(cx));
                    match passes() {
                        0 => {
                            feed.update(cx, |view, cx| view.jump_to_latest(cx));
                            Phase::Stream(STREAM_FRAMES)
                        }
                        n => Phase::Pass(n, true),
                    }
                }
                Phase::Pass(n, true) if top.0 == 0 && stuck >= 5 => {
                    print_memory(&format!("pass{n}_top"), rows);
                    print_owners(&state.peak, &feed, cx);
                    Phase::Pass(n, false)
                }
                Phase::Pass(n, false) if at_end || stuck >= 5 => {
                    print_memory(&format!("pass{n}_end"), rows);
                    print_owners(&state.peak, &feed, cx);
                    let (bytes, (asked, decoded, evicted)) = feed.read(cx).media_counts();
                    let (diffs, (jobs, here, stopped)) = feed.read(cx).diff_counts();
                    println!(
                        "BENCH media thumb_bytes={bytes} asked={asked} decoded={decoded} evicted={evicted} diffs_held={diffs} diff_jobs={jobs} diff_here={here} diff_stopped={stopped}"
                    );
                    if n > 1 {
                        Phase::Pass(n - 1, true)
                    } else {
                        feed.update(cx, |view, cx| view.jump_to_latest(cx));
                        Phase::Stream(STREAM_FRAMES)
                    }
                }
                phase @ Phase::Pass(..) => phase,
                Phase::Stream(0) => {
                    print_memory("open", rows);
                    print_owners(&state.peak, &feed, cx);
                    let (blocks, jobs, lines) = feed.read(cx).code_counts();
                    println!(
                        "BENCH code blocks_held={blocks} jobs={jobs} lines_highlighted={lines}"
                    );
                    sidebar.update(cx, |sidebar, cx| {
                        sidebar.select_next(&SelectNextSession, window, cx);
                    });
                    Phase::Switched(SWITCH_FRAMES)
                }
                Phase::Stream(n) => Phase::Stream(n - 1),
                Phase::Switched(0) => {
                    // `report` borrows the state again.
                    drop(state);
                    let rows = feed.read(cx).model().feed().len();
                    print_memory("switched", rows);
                    let peak = self.0.borrow().peak.clone();
                    print_owners(&peak, &feed, cx);
                    self.report();
                    cx.quit();
                    return;
                }
                Phase::Switched(n) => Phase::Switched(n - 1),
            }
        };
        self.0.borrow_mut().phase = next;
        self.schedule(feed, sidebar, window);
    }

    /// Reads private memory once a frame; past the highest so far by a
    /// megabyte, notes who holds what (it walks the feed, so not every
    /// frame).
    fn watch_peak(&self, feed: &Entity<FeedView>, phase: Phase, cx: &App) {
        let Ok(memory) = navak_win::process::memory_of(std::process::id()) else {
            return;
        };
        let private = memory.private_bytes;
        if private < self.0.borrow().peak.0 + (1 << 20) {
            return;
        }
        let owners = feed.read(cx).owners();
        self.0.borrow_mut().peak = (
            private,
            format!(
                "private_mb={:.1} phase={phase:?} {owners}",
                private as f64 / 1_048_576.
            ),
        );
    }

    fn report(&self) {
        let state = self.0.borrow();
        for (name, samples) in [
            ("history", &state.history),
            ("page", &state.page),
            ("scroll", &state.scroll),
            ("steps", &state.steps),
            ("select", &state.select),
            ("passes", &state.passes),
            ("stream", &state.stream),
        ] {
            if let Some(line) = stats_line(&format!("{name}_work"), &samples.work) {
                println!("RESULT {line}");
            }
            if let Some(line) = stats_line(&format!("{name}_interval"), &samples.interval) {
                println!("RESULT {line}");
            }
        }
    }
}

/// Selects [`SELECT_ROWS`] rows from the top and copies them from the
/// model, printing how long the copy took and what it gave.
fn select_and_copy(view: &mut FeedView, cx: &mut gpui_kit::Context<FeedView>) {
    let rows = view.model().feed().len();
    let last = SELECT_ROWS.min(rows.saturating_sub(1));
    view.select_range((0, 0), (last, super::copy::END), cx);
    let start = Instant::now();
    let text = view.selected_text().unwrap_or_default();
    let ms = start.elapsed().as_secs_f64() * 1000.;
    println!(
        "BENCH select rows={} chars={} copy_ms={ms:.2}",
        last + 1,
        text.chars().count()
    );
}

fn print_memory(label: &str, rows: usize) {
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

/// Who holds the feed's memory now, and at the highest point so far.
fn print_owners(peak: &(u64, String), feed: &Entity<FeedView>, cx: &App) {
    println!("OWNERS now {}", feed.read(cx).owners());
    println!("OWNERS peak {}", peak.1);
}
