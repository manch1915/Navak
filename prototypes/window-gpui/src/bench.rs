//! Unattended measurement driver.
//!
//! Two per-frame numbers are collected:
//! - *interval*: time between consecutive next-frame callbacks. GPUI runs
//!   them at the start of every frame request, which the Windows backend paces
//!   from the compositor clock, so this is what the user sees: 16.7 ms at
//!   60 Hz when every frame makes it, a multiple of it when frames drop.
//! - *work*: from the start of the root view's render to the end of the
//!   update that also lays out, paints and presents the frame (a deferred
//!   effect runs after `present`). This is the CPU cost of one frame.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui_kit::component::text::{TextViewMotion, TextViewState};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, Modifiers, PlatformInput, ScrollDelta,
    ScrollEvent, Window, point, px,
};

use crate::app::{COMPOSER_HEIGHT, HEADER_HEIGHT, Prototype, SIDEBAR_WIDTH};
use crate::data::{self, Rng};
use crate::winmetrics;

/// Budget for one frame at 60 Hz.
const FRAME_BUDGET_MS: f64 = 1000.0 / 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Run the whole scripted measurement and exit.
    Bench,
    /// Report the first frame and exit at once.
    Startup,
    /// Open the window and stay idle for external memory sampling.
    Stand,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    pub messages: usize,
    pub sessions: usize,
    pub seed: u64,
    /// Pixels scrolled per frame.
    pub step: f32,
    pub hold: Duration,
    pub idle: Duration,
    pub stream: Duration,
    pub stream_hz: u32,
    /// How long to stay open in `Stand` mode; zero means until closed.
    pub stand: Duration,
    pub skip_scroll: bool,
    /// Row to show first in Stand mode, for visual checks.
    pub start_at: Option<usize>,
    /// Place the window outside every display.
    pub offscreen: bool,
}

pub fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default()
}

type FirstFrameCallback = Box<dyn FnOnce(&mut App)>;

/// Render-side timing hooks shared between the view and the driver.
pub struct Probe {
    process_start: Instant,
    frame_start: Cell<Option<Instant>>,
    first_frame_done: Cell<bool>,
    pub recording: Cell<bool>,
    pub work_ms: RefCell<Vec<f64>>,
    pub renders: Cell<u64>,
    on_first_frame: RefCell<Option<FirstFrameCallback>>,
}

impl Probe {
    pub fn new(process_start: Instant) -> Rc<Self> {
        Rc::new(Self {
            process_start,
            frame_start: Cell::new(None),
            first_frame_done: Cell::new(false),
            recording: Cell::new(false),
            work_ms: RefCell::new(Vec::new()),
            renders: Cell::new(0),
            on_first_frame: RefCell::new(None),
        })
    }

    /// Run callback once the first frame has been presented. The first
    /// frame may already be out when the window opens, so run it at once then.
    pub fn set_on_first_frame(&self, callback: impl FnOnce(&mut App) + 'static, cx: &mut App) {
        if self.first_frame_done.get() {
            callback(cx);
        } else {
            *self.on_first_frame.borrow_mut() = Some(Box::new(callback));
        }
    }

    /// Called at the top of the root view's render.
    pub fn frame_begin(self: &Rc<Self>, cx: &mut App) {
        self.renders.set(self.renders.get() + 1);
        self.frame_start.set(Some(Instant::now()));
        let probe = self.clone();
        // Deferred effects flush once the window update that renders, paints
        // and presents this frame has returned.
        cx.defer(move |cx| probe.frame_end(cx));
    }

    fn frame_end(&self, cx: &mut App) {
        let Some(start) = self.frame_start.take() else {
            return;
        };
        if self.recording.get() {
            self.work_ms
                .borrow_mut()
                .push(start.elapsed().as_secs_f64() * 1000.0);
        }
        if !self.first_frame_done.replace(true) {
            println!(
                "FIRST_FRAME in_process_ms={:.1} first_frame_work_ms={:.1} unix_ns={}",
                self.process_start.elapsed().as_secs_f64() * 1000.0,
                start.elapsed().as_secs_f64() * 1000.0,
                unix_nanos()
            );
            if let Some(callback) = self.on_first_frame.borrow_mut().take() {
                callback(cx);
            }
        }
    }
}

/// Order statistics over a sample, in milliseconds.
pub struct Stats {
    pub count: usize,
    pub median: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
    pub over_budget: f64,
}

impl Stats {
    pub fn of(samples: &[f64]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let mut sorted = samples.to_vec();
        sorted.sort_by(f64::total_cmp);
        let at = |q: f64| sorted[((sorted.len() - 1) as f64 * q).round() as usize];
        // Intervals are quantised to the refresh period, so a frame that is
        // exactly on budget reads 16.6–16.8 ms; a small tolerance avoids
        // counting those as late.
        let late = sorted
            .iter()
            .filter(|ms| **ms > FRAME_BUDGET_MS + 1.0)
            .count();
        Some(Self {
            count: sorted.len(),
            median: at(0.5),
            p95: at(0.95),
            p99: at(0.99),
            max: sorted[sorted.len() - 1],
            over_budget: late as f64 / sorted.len() as f64,
        })
    }

    fn line(&self, label: &str) -> String {
        format!(
            "{label}_n={} {label}_med={:.2} {label}_p95={:.2} {label}_p99={:.2} {label}_max={:.2} {label}_late_share={:.4}",
            self.count, self.median, self.p95, self.p99, self.max, self.over_budget
        )
    }
}

fn print_checkpoint(name: &str) {
    let memory = winmetrics::memory();
    println!(
        "CHECKPOINT name={name} private_bytes_mb={:.1} working_set_mb={:.1} peak_working_set_mb={:.1} unix_ns={}",
        memory.private_bytes as f64 / 1_048_576.0,
        memory.working_set as f64 / 1_048_576.0,
        memory.peak_working_set as f64 / 1_048_576.0,
        unix_nanos()
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Baseline { frames_left: u32 },
    FeedToTop { frames_left: u32 },
    FeedDown,
    FeedUp,
    SessionsDown,
    SessionsUp,
    Streaming,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Baseline { .. } => "baseline",
            Phase::FeedToTop { .. } => "feed_to_top",
            Phase::FeedDown => "feed_down",
            Phase::FeedUp => "feed_up",
            Phase::SessionsDown => "sessions_down",
            Phase::SessionsUp => "sessions_up",
            Phase::Streaming => "stream",
        }
    }

    /// Whether frame samples of this phase are reported.
    fn recorded(self) -> bool {
        !matches!(self, Phase::FeedToTop { .. })
    }
}

struct Driver {
    config: Config,
    handle: AnyWindowHandle,
    view: Entity<Prototype>,
    probe: Rc<Probe>,
    phase: Phase,
    last_tick: Option<Instant>,
    intervals: Vec<f64>,
    phase_start: Instant,
    cpu_at_phase_start: Duration,
    /// Last observed scroll position and how many frames it stayed put.
    last_position: (usize, i64),
    stuck_frames: u32,
    stream_chunks: u32,
    /// Display refresh period measured in the baseline phase.
    refresh_ms: f64,
    /// Set by the streaming task once it has appended its last chunk.
    stream_done: Rc<Cell<bool>>,
}

/// Frames slower than this are logged individually.
const HITCH_MS: f64 = 50.0;

/// Number of frames without movement that means the end was reached.
const STUCK_LIMIT: u32 = 8;

pub fn start(
    config: Config,
    handle: AnyWindowHandle,
    view: Entity<Prototype>,
    probe: Rc<Probe>,
    cx: &mut App,
) {
    match config.mode {
        Mode::Startup => {
            cx.quit();
        }
        Mode::Stand => {
            print_checkpoint("startup");
            if let Some(ix) = config.start_at {
                let scroller = view.read(cx).scroller.clone();
                scroller.update(cx, |state, cx| {
                    state.scroll_to_item(ix, cx);
                });
            }
            if !config.stand.is_zero() {
                let stand = config.stand;
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(stand).await;
                    cx.update(|cx| {
                        print_checkpoint("stand_end");
                        cx.quit();
                    });
                })
                .detach();
            }
        }
        Mode::Bench => {
            let hold = config.hold;
            let skip_scroll = config.skip_scroll;
            let driver = Rc::new(RefCell::new(Driver {
                config,
                handle,
                view,
                probe,
                phase: Phase::Baseline { frames_left: 120 },
                last_tick: None,
                intervals: Vec::new(),
                phase_start: Instant::now(),
                cpu_at_phase_start: Duration::ZERO,
                last_position: (usize::MAX, 0),
                stuck_frames: 0,
                stream_chunks: 0,
                refresh_ms: 0.0,
                stream_done: Rc::new(Cell::new(false)),
            }));
            print_checkpoint("startup");
            cx.spawn(async move |cx| {
                cx.background_executor().timer(hold).await;
                let _ = cx.update_window(handle, |_, window, cx| {
                    println!(
                        "WINDOW active={} scale={}",
                        window.is_window_active(),
                        window.scale_factor()
                    );
                    if skip_scroll {
                        after_scroll(driver.clone(), cx);
                    } else {
                        begin_phase(&driver, Phase::Baseline { frames_left: 120 });
                        schedule(driver.clone(), window);
                    }
                });
            })
            .detach();
        }
    }
}

fn begin_phase(driver: &Rc<RefCell<Driver>>, phase: Phase) {
    let mut d = driver.borrow_mut();
    d.phase = phase;
    d.last_tick = None;
    d.intervals.clear();
    d.phase_start = Instant::now();
    d.cpu_at_phase_start = winmetrics::cpu_time();
    d.last_position = (usize::MAX, 0);
    d.stuck_frames = 0;
    d.probe.work_ms.borrow_mut().clear();
    d.probe.recording.set(phase.recorded());
}

fn end_phase(driver: &Rc<RefCell<Driver>>, window: &Window) {
    let d = driver.borrow();
    d.probe.recording.set(false);
    if !d.phase.recorded() {
        return;
    }
    let wall = d.phase_start.elapsed();
    let cpu = winmetrics::cpu_time().saturating_sub(d.cpu_at_phase_start);
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1) as f64;
    let cpu_one_core = cpu.as_secs_f64() / wall.as_secs_f64().max(1e-9) * 100.0;
    let mut line = format!(
        "RESULT phase={} messages={} wall_s={:.2} cpu_pct_of_one_core={:.1} cpu_pct_of_all_cores={:.1} active={}",
        d.phase.name(),
        d.config.messages,
        wall.as_secs_f64(),
        cpu_one_core,
        cpu_one_core / cores,
        window.is_window_active()
    );
    if let Some(stats) = Stats::of(&d.intervals) {
        line.push(' ');
        line.push_str(&stats.line("interval"));
        if d.refresh_ms > 0.0 {
            // A frame that took longer than 1.5 refresh periods missed at
            // least one vsync at the display's native rate.
            let missed = d
                .intervals
                .iter()
                .filter(|ms| **ms > d.refresh_ms * 1.5)
                .count();
            line.push_str(&format!(
                " refresh_ms={:.2} missed_vsync_share={:.4}",
                d.refresh_ms,
                missed as f64 / d.intervals.len() as f64
            ));
        }
    }
    if let Some(stats) = Stats::of(&d.probe.work_ms.borrow()) {
        line.push(' ');
        line.push_str(&stats.line("work"));
    }
    if d.phase == Phase::Streaming {
        line.push_str(&format!(
            " chunks={} chunks_per_s={:.1}",
            d.stream_chunks,
            d.stream_chunks as f64 / wall.as_secs_f64().max(1e-9)
        ));
    }
    println!("{line}");
}

fn schedule(driver: Rc<RefCell<Driver>>, window: &Window) {
    window.on_next_frame(move |window, cx| tick(driver, window, cx));
}

fn scroll_at(window: &mut Window, cx: &mut App, x: f32, y: f32, dy: f32) {
    let event = ScrollEvent {
        position: point(px(x), px(y)),
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        modifiers: Modifiers::default(),
        ..Default::default()
    };
    window.dispatch_event(PlatformInput::Scroll(event), cx);
}

fn feed_point(window: &Window) -> (f32, f32) {
    let viewport = window.viewport_size();
    let sidebar = f32::from(SIDEBAR_WIDTH);
    let top = f32::from(HEADER_HEIGHT);
    let bottom = f32::from(COMPOSER_HEIGHT);
    let width = f32::from(viewport.width);
    let height = f32::from(viewport.height);
    (
        sidebar + (width - sidebar) / 2.0,
        top + (height - top - bottom) / 2.0,
    )
}

fn sidebar_point(window: &Window) -> (f32, f32) {
    let height = f32::from(window.viewport_size().height);
    (f32::from(SIDEBAR_WIDTH) / 2.0, height / 2.0)
}

/// Record the position and report whether it has stopped changing.
fn settled(driver: &Rc<RefCell<Driver>>, position: (usize, i64)) -> bool {
    let mut d = driver.borrow_mut();
    if d.last_position == position {
        d.stuck_frames += 1;
    } else {
        d.stuck_frames = 0;
        d.last_position = position;
    }
    d.stuck_frames >= STUCK_LIMIT
}

fn feed_position(driver: &Rc<RefCell<Driver>>, cx: &App) -> (usize, i64) {
    let view = driver.borrow().view.clone();
    let top = view.read(cx).scroller.read(cx).logical_scroll_top();
    (top.item_ix, (f32::from(top.offset_in_item) * 10.0) as i64)
}

fn sessions_position(driver: &Rc<RefCell<Driver>>, cx: &App) -> (usize, i64) {
    let view = driver.borrow().view.clone();
    let offset = view.read(cx).sessions_scroll.base_handle().offset();
    (0, (f32::from(offset.y) * 10.0) as i64)
}

fn tick(driver: Rc<RefCell<Driver>>, window: &mut Window, cx: &mut App) {
    let now = Instant::now();
    {
        let mut d = driver.borrow_mut();
        if let Some(last) = d.last_tick {
            let interval = now.duration_since(last).as_secs_f64() * 1000.0;
            d.intervals.push(interval);
            if interval > HITCH_MS && d.phase.recorded() {
                let view = d.view.clone();
                let top = view.read(cx).scroller.read(cx).logical_scroll_top();
                println!(
                    "HITCH phase={} interval_ms={interval:.1} frame={} feed_top_item={} offset_in_item={:.0}",
                    d.phase.name(),
                    d.intervals.len(),
                    top.item_ix,
                    f32::from(top.offset_in_item)
                );
            }
        }
        d.last_tick = Some(now);
    }
    let (phase, step) = {
        let d = driver.borrow();
        (d.phase, d.config.step)
    };
    match phase {
        Phase::Baseline { frames_left } => {
            // An idle frame source: no scrolling, measures the refresh period.
            if frames_left == 0 {
                end_phase(&driver, window);
                {
                    let mut d = driver.borrow_mut();
                    d.refresh_ms = Stats::of(&d.intervals).map_or(0.0, |s| s.median);
                }
                let view = driver.borrow().view.clone();
                view.read(cx).scroller.clone().update(cx, |state, cx| {
                    state.scroll_to_item(0, cx);
                });
                begin_phase(&driver, Phase::FeedToTop { frames_left: 10 });
            } else {
                driver.borrow_mut().phase = Phase::Baseline {
                    frames_left: frames_left - 1,
                };
                // Keep frames coming without other demand.
                window.refresh();
            }
        }
        Phase::FeedToTop { frames_left } => {
            if frames_left == 0 {
                end_phase(&driver, window);
                begin_phase(&driver, Phase::FeedDown);
            } else {
                driver.borrow_mut().phase = Phase::FeedToTop {
                    frames_left: frames_left - 1,
                };
                window.refresh();
            }
        }
        Phase::FeedDown | Phase::FeedUp => {
            let position = feed_position(&driver, cx);
            let at_top = position == (0, 0);
            let done = if phase == Phase::FeedUp {
                at_top
            } else {
                settled(&driver, position)
            };
            if done {
                end_phase(&driver, window);
                if phase == Phase::FeedDown {
                    begin_phase(&driver, Phase::FeedUp);
                } else {
                    begin_phase(&driver, Phase::SessionsDown);
                }
            } else {
                let (x, y) = feed_point(window);
                let dy = if phase == Phase::FeedDown {
                    -step
                } else {
                    step
                };
                scroll_at(window, cx, x, y, dy);
            }
        }
        Phase::SessionsDown | Phase::SessionsUp => {
            let position = sessions_position(&driver, cx);
            let done = if phase == Phase::SessionsUp {
                position.1 == 0
            } else {
                settled(&driver, position)
            };
            if done {
                end_phase(&driver, window);
                if phase == Phase::SessionsDown {
                    begin_phase(&driver, Phase::SessionsUp);
                } else {
                    after_scroll(driver, cx);
                    return;
                }
            } else {
                let (x, y) = sidebar_point(window);
                let dy = if phase == Phase::SessionsDown {
                    -step
                } else {
                    step
                };
                scroll_at(window, cx, x, y, dy);
            }
        }
        Phase::Streaming => {
            if driver.borrow().stream_done.get() {
                end_phase(&driver, window);
                finish(driver, cx);
                return;
            }
            // No forced redraw: frames are drawn only when streamed text
            // arrives, as in the product.
        }
    }
    schedule(driver, window);
}

/// Memory checkpoint, idle minute, then the streaming test.
fn after_scroll(driver: Rc<RefCell<Driver>>, cx: &mut App) {
    print_checkpoint("after_scroll");
    let (hold, idle, handle) = {
        let d = driver.borrow();
        (d.config.hold, d.config.idle, d.handle)
    };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(hold).await;
        if !idle.is_zero() {
            cx.background_executor().timer(idle).await;
            cx.update(|_| print_checkpoint("idle"));
            cx.background_executor().timer(hold).await;
        }
        let _ = cx.update_window(handle, |_, window, cx| start_stream(driver, window, cx));
    })
    .detach();
}

fn start_stream(driver: Rc<RefCell<Driver>>, window: &mut Window, cx: &mut App) {
    let (view, duration, hz, seed, done) = {
        let d = driver.borrow();
        (
            d.view.clone(),
            d.config.stream,
            d.config.stream_hz.max(1),
            d.config.seed,
            d.stream_done.clone(),
        )
    };
    let state = cx.new(|cx| {
        TextViewState::markdown("## Потоковый ответ\n\nНачало ответа:", cx)
            .motion(TextViewMotion::default())
    });
    let (feed, scroller) = {
        let prototype = view.read(cx);
        (prototype.feed.clone(), prototype.scroller.clone())
    };
    feed.update(cx, |feed, cx| {
        feed.start_stream(state.clone());
        cx.notify();
    });
    scroller.update(cx, |scroller, cx| {
        scroller.append(1, cx);
        scroller.scroll_to_end(cx);
    });
    begin_phase(&driver, Phase::Streaming);
    let period = Duration::from_secs_f64(1.0 / f64::from(hz));
    let total = (duration.as_secs_f64() * f64::from(hz)).round() as u32;
    let counter = driver.clone();
    cx.spawn(async move |cx| {
        let mut rng = Rng::new(seed ^ 0x057E_AA11);
        let started = Instant::now();
        for i in 1..=total {
            // Absolute deadlines so timer slack does not accumulate.
            let deadline = started + period * i;
            let wait = deadline.saturating_duration_since(Instant::now());
            cx.background_executor().timer(wait).await;
            let chunk = data::stream_chunk(&mut rng);
            cx.update(|cx| {
                state.update(cx, |state, cx| state.push_str(&chunk, cx));
            });
            counter.borrow_mut().stream_chunks += 1;
        }
        done.set(true);
    })
    .detach();
    let _ = feed.read(cx).len();
    schedule(driver, window);
}

fn finish(driver: Rc<RefCell<Driver>>, cx: &mut App) {
    let (hold, renders) = {
        let d = driver.borrow();
        (d.config.hold, d.probe.renders.get())
    };
    println!("RENDERS total={renders}");
    print_checkpoint("after_stream");
    cx.spawn(async move |cx| {
        cx.background_executor().timer(hold).await;
        cx.update(|cx| {
            println!("DONE");
            cx.quit();
        });
    })
    .detach();
}
