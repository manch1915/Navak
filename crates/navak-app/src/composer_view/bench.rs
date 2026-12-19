//! A measurement of the message field (`navak-app --bench-composer`), with
//! a session open against the stand-in engine (`scripts/composer-check.ps1
//! -Bench`).
//!
//! Frame by frame, without input from the desktop:
//!
//! 1. *fill*: [`FILL_CHARS`] characters typed into the field,
//!    [`CHUNK_CHARS`] a frame; the time of each insertion is the handler.
//! 2. *keys10k*: [`KEY_FRAMES`] real keystrokes through the window's keymap
//!    with those characters in the field, one a frame.
//! 3. *paste*: [`PASTE_BYTES`] inserted at once (a paste of 1 MiB), then
//!    *after_paste*: [`AFTER_FRAMES`] frames of nothing.
//! 4. *keys1m*: keystrokes again with the pasted text in the field.
//! 5. *sync*: the model read from the field once, as `Enter` reads it.
//!
//! Each phase prints a `BENCH` line with the handler and frame times
//! ([`crate::scroll_bench::stats_line`]); memory at the end; the window
//! closes. Frame *work* runs from the start of the field's render to the end
//! of the update that presents the frame.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::{App, Entity, Keystroke, Window};

use super::ComposerView;
use super::probe::sample_text;
use crate::scroll_bench::stats_line;

/// Characters typed in the *fill* phase.
pub const FILL_CHARS: usize = 10_000;
/// Characters per frame while filling.
pub const CHUNK_CHARS: usize = 50;
/// Keystrokes measured with a full field.
pub const KEY_FRAMES: u32 = 120;
/// Bytes of the paste.
pub const PASTE_BYTES: usize = 1 << 20;
/// Frames measured after the paste.
pub const AFTER_FRAMES: u32 = 60;
/// Frames before the measurement starts.
const SETTLE_FRAMES: u32 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Settle(u32),
    Fill,
    Keys10k(u32),
    Paste,
    AfterPaste(u32),
    Keys1m(u32),
    Done,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Self::Fill => "fill",
            Self::Keys10k(_) => "keys10k",
            Self::Paste => "paste",
            Self::AfterPaste(_) => "after_paste",
            Self::Keys1m(_) => "keys1m",
            Self::Settle(_) | Self::Done => "",
        }
    }
}

#[derive(Default)]
struct Samples {
    handler: Vec<f64>,
    work: Vec<f64>,
}

struct State {
    phase: Phase,
    started: bool,
    frame_start: Option<Instant>,
    typed: usize,
    samples: Vec<(&'static str, Samples)>,
}

impl State {
    fn samples(&mut self, label: &'static str) -> &mut Samples {
        if let Some(index) = self.samples.iter().position(|(l, _)| *l == label) {
            return &mut self.samples[index].1;
        }
        self.samples.push((label, Samples::default()));
        let last = self.samples.len() - 1;
        &mut self.samples[last].1
    }
}

/// The measurement; cheap to clone.
#[derive(Clone)]
pub struct ComposerBench(Rc<RefCell<State>>);

impl Default for ComposerBench {
    fn default() -> Self {
        Self::new()
    }
}

impl ComposerBench {
    /// A measurement waiting for a session.
    pub fn new() -> Self {
        Self(Rc::new(RefCell::new(State {
            phase: Phase::Settle(SETTLE_FRAMES),
            started: false,
            frame_start: None,
            typed: 0,
            samples: Vec::new(),
        })))
    }

    /// Call at the top of the field's render: times this frame.
    pub fn frame_begin(&self, cx: &mut App) {
        let label = {
            let state = self.0.borrow();
            if !state.started {
                return;
            }
            state.phase.label()
        };
        if label.is_empty() {
            return;
        }
        self.0.borrow_mut().frame_start = Some(Instant::now());
        let this = self.clone();
        cx.defer(move |_| {
            let mut state = this.0.borrow_mut();
            if let Some(start) = state.frame_start.take() {
                let ms = start.elapsed().as_secs_f64() * 1000.;
                state.samples(label).work.push(ms);
            }
        });
    }

    /// Starts once a session is open; later calls do nothing.
    pub fn start(&self, field: Entity<ComposerView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        println!("BENCH composer fill_chars={FILL_CHARS} paste_bytes={PASTE_BYTES}");
        self.schedule(field, window);
    }

    fn schedule(&self, field: Entity<ComposerView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(field, window, cx));
    }

    fn tick(&self, field: Entity<ComposerView>, window: &mut Window, cx: &mut App) {
        field.update(cx, |_, cx| cx.notify());
        let phase = self.0.borrow().phase;
        let next = match phase {
            Phase::Settle(0) => {
                field.update(cx, |view, cx| view.take_focus(window, cx));
                Phase::Fill
            }
            Phase::Settle(n) => Phase::Settle(n - 1),
            Phase::Fill => {
                let chunk: String = "Набираю текст, typing text. "
                    .chars()
                    .cycle()
                    .take(CHUNK_CHARS)
                    .collect();
                let ms = timed(|| field.update(cx, |view, cx| view.type_text(&chunk, window, cx)));
                let mut state = self.0.borrow_mut();
                state.samples("fill").handler.push(ms);
                state.typed += CHUNK_CHARS;
                if state.typed >= FILL_CHARS {
                    Phase::Keys10k(KEY_FRAMES)
                } else {
                    Phase::Fill
                }
            }
            Phase::Keys10k(n) | Phase::Keys1m(n) => {
                let ms = press_key(window, cx);
                self.0.borrow_mut().samples(phase.label()).handler.push(ms);
                match (phase, n) {
                    (Phase::Keys10k(_), 0) => Phase::Paste,
                    (Phase::Keys10k(_), n) => Phase::Keys10k(n - 1),
                    (_, 0) => Phase::Done,
                    (_, n) => Phase::Keys1m(n - 1),
                }
            }
            Phase::Paste => {
                let text = sample_text(PASTE_BYTES);
                let (library, field_ms) =
                    field.update(cx, |view, cx| view.type_text_timed(&text, window, cx));
                println!("BENCH paste_split input_insert_ms={library:.2} field_ms={field_ms:.3}");
                self.0
                    .borrow_mut()
                    .samples("paste")
                    .handler
                    .push(library + field_ms);
                Phase::AfterPaste(AFTER_FRAMES)
            }
            Phase::AfterPaste(0) => Phase::Keys1m(KEY_FRAMES),
            Phase::AfterPaste(n) => Phase::AfterPaste(n - 1),
            Phase::Done => Phase::Done,
        };
        self.0.borrow_mut().phase = next;
        if next == Phase::Done {
            self.finish(&field, cx);
            cx.quit();
            return;
        }
        self.schedule(field, window);
    }

    fn finish(&self, field: &Entity<ComposerView>, cx: &mut App) {
        let ms = timed(|| {
            field.update(cx, |view, cx| {
                view.model(cx);
            })
        });
        let (bytes, chars) = field.update(cx, |view, cx| {
            let text = view.model(cx).buffer().text();
            (text.len(), text.chars().count())
        });
        println!("BENCH sync_ms={ms:.2} bytes={bytes} chars={chars}");
        let state = self.0.borrow();
        for (label, samples) in &state.samples {
            let handler = stats_line("handler", &samples.handler).unwrap_or_default();
            let work = stats_line("work", &samples.work).unwrap_or_default();
            println!("BENCH {label} {handler} {work}");
        }
        match navak_win::process::snapshot() {
            Ok(snapshot) => match snapshot.get(std::process::id()) {
                Some(process) => println!(
                    "MEMORY composer working_set_mb={:.1} private_mb={:.1}",
                    process.working_set_bytes as f64 / 1_048_576.,
                    process.private_bytes as f64 / 1_048_576.
                ),
                None => println!("MEMORY composer unknown"),
            },
            Err(error) => println!("MEMORY composer error={error}"),
        }
        println!("BENCH done");
    }
}

/// Milliseconds `work` takes.
fn timed(work: impl FnOnce()) -> f64 {
    let start = Instant::now();
    work();
    start.elapsed().as_secs_f64() * 1000.
}

/// One real keystroke through the keymap and the input; its time.
fn press_key(window: &mut Window, cx: &mut App) -> f64 {
    match Keystroke::parse("x->x") {
        Ok(keystroke) => timed(|| {
            window.dispatch_keystroke(keystroke, cx);
        }),
        Err(_) => 0.,
    }
}
