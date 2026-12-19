//! A measurement of the session panel scrolling (`navak-app --bench-scroll`).
//!
//! Once the first full list is in, the panel is scrolled from the top to
//! the end and back by a fixed step every frame, programmatically: no input
//! is synthesised and the window takes no focus, so it runs on a machine in
//! use. Two numbers per frame:
//!
//! - *work*: from the start of the window's render to the end of the update
//!   that lays out, paints and presents the frame (a deferred effect runs
//!   after `present`). The processor cost of one frame.
//! - *interval*: time between two frames. Paced by the display, and by GPUI's
//!   cap on windows that are not in front, so it says little without the
//!   work number.
//!
//! The result goes to standard output as `RESULT` lines, with the process
//! memory, and the window closes.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::{App, Entity, Window, px};

use crate::sidebar::Sidebar;

/// Pixels scrolled per frame: three to four session rows come in every
/// frame, faster than a wheel, so 5 000 rows pass in under a minute each way
/// even at the 30 frames a window behind others gets.
const STEP_PX: f32 = 160.;
/// Frames before scrolling starts, so start-up work is not counted.
const SETTLE_FRAMES: u32 = 30;
/// Frames without movement that mean the top of the list was reached.
const STUCK_FRAMES: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Settle(u32),
    Down,
    Up,
}

struct State {
    phase: Phase,
    last_tick: Option<Instant>,
    frame_start: Option<Instant>,
    recording: bool,
    intervals: Vec<f64>,
    work: Vec<f64>,
    last_position: (usize, i64),
    stuck: u32,
    started: bool,
}

/// The measurement; cheap to clone, shared by the window and its frame
/// callbacks.
#[derive(Clone)]
pub struct ScrollBench(Rc<RefCell<State>>);

impl Default for ScrollBench {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollBench {
    /// A measurement waiting for the list.
    pub fn new() -> Self {
        Self(Rc::new(RefCell::new(State {
            phase: Phase::Settle(SETTLE_FRAMES),
            last_tick: None,
            frame_start: None,
            recording: false,
            intervals: Vec::new(),
            work: Vec::new(),
            last_position: (usize::MAX, 0),
            stuck: 0,
            started: false,
        })))
    }

    /// Call at the top of the window's render: starts timing this frame.
    pub fn frame_begin(&self, cx: &mut App) {
        if !self.0.borrow().recording {
            return;
        }
        self.0.borrow_mut().frame_start = Some(Instant::now());
        let this = self.clone();
        // Deferred effects run once the update that renders, paints and
        // presents this frame has returned.
        cx.defer(move |_| {
            let mut state = this.0.borrow_mut();
            if let Some(start) = state.frame_start.take() {
                state.work.push(start.elapsed().as_secs_f64() * 1000.);
            }
        });
    }

    /// Starts scrolling `sidebar` once; later calls do nothing.
    pub fn start(&self, sidebar: Entity<Sidebar>, window: &Window, cx: &App) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        println!("BENCH sessions={}", sidebar.read(cx).len());
        self.schedule(sidebar, window);
    }

    fn schedule(&self, sidebar: Entity<Sidebar>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(sidebar, window, cx));
    }

    fn tick(&self, sidebar: Entity<Sidebar>, window: &mut Window, cx: &mut App) {
        let now = Instant::now();
        let phase = {
            let mut state = self.0.borrow_mut();
            if state.recording
                && let Some(last) = state.last_tick
            {
                state
                    .intervals
                    .push(now.duration_since(last).as_secs_f64() * 1000.);
            }
            state.last_tick = Some(now);
            state.phase
        };
        let step = match phase {
            Phase::Settle(0) => {
                let mut state = self.0.borrow_mut();
                state.phase = Phase::Down;
                state.recording = true;
                STEP_PX
            }
            Phase::Settle(left) => {
                self.0.borrow_mut().phase = Phase::Settle(left - 1);
                0.
            }
            Phase::Down => STEP_PX,
            Phase::Up => -STEP_PX,
        };
        let (position, at_end) = sidebar.update(cx, |sidebar, cx| {
            let list = sidebar.list_state();
            // `scroll_by` does not stop at the end by itself; layout clamps
            // only what is drawn.
            let at_end = list.is_scrolled_to_end() == Some(true);
            if step < 0. || (step > 0. && !at_end) {
                list.scroll_by(px(step));
            }
            cx.notify();
            let top = list.logical_scroll_top();
            (
                (top.item_ix, (f32::from(top.offset_in_item) * 10.) as i64),
                at_end,
            )
        });
        if phase != Phase::Down && phase != Phase::Up {
            self.schedule(sidebar, window);
            return;
        }
        let reached_end = {
            let mut state = self.0.borrow_mut();
            if state.last_position == position {
                state.stuck += 1;
            } else {
                state.stuck = 0;
                state.last_position = position;
            }
            state.stuck >= STUCK_FRAMES || (phase == Phase::Down && at_end)
        };
        if !reached_end {
            self.schedule(sidebar, window);
            return;
        }
        if phase == Phase::Down {
            let mut state = self.0.borrow_mut();
            state.phase = Phase::Up;
            state.stuck = 0;
            drop(state);
            self.schedule(sidebar, window);
            return;
        }
        self.report();
        cx.quit();
    }

    fn report(&self) {
        let state = self.0.borrow();
        if let Some(line) = stats_line("work", &state.work) {
            println!("RESULT {line}");
        }
        if let Some(line) = stats_line("interval", &state.intervals) {
            println!("RESULT {line}");
        }
        match navak_win::process::snapshot() {
            Ok(snapshot) => match snapshot.get(std::process::id()) {
                Some(process) => println!(
                    "MEMORY working_set_mb={:.1} private_mb={:.1}",
                    process.working_set_bytes as f64 / 1_048_576.,
                    process.private_bytes as f64 / 1_048_576.
                ),
                None => println!("MEMORY unknown"),
            },
            Err(error) => println!("MEMORY error={error}"),
        }
    }
}

/// `count`, median, p95, p99 and the worst of `samples`, in milliseconds,
/// plus the share of frames over the 60 Hz budget.
pub fn stats_line(label: &str, samples: &[f64]) -> Option<String> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let at = |q: f64| sorted[((sorted.len() - 1) as f64 * q).round() as usize];
    let over = sorted.iter().filter(|ms| **ms > 16.7).count();
    Some(format!(
        "{label}_n={} {label}_p50={:.2} {label}_p95={:.2} {label}_p99={:.2} {label}_max={:.2} {label}_over_16_7ms={}",
        sorted.len(),
        at(0.5),
        at(0.95),
        at(0.99),
        sorted[sorted.len() - 1],
        over
    ))
}
