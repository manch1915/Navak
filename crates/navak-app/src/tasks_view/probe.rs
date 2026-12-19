//! A check of the task strip and the next-step button without live input
//! (`navak-app --tasks-act=…`).
//!
//! Once the open session's feed shows rows, the steps run one after
//! another and a `TASKS` line after each says what the strip and the field
//! show, in counts and states, never the text. Steps: `wait:<frames>`,
//! `focus` (focus into the message field), `type:<text>` (into the field),
//! `clear` (empty the field), `key:<keys>` (a real keystroke through the
//! window's keymap: `ctrl-t`, `up`, `down`, `enter`, `escape`, `tab`,
//! `right`, `f6`), `click:next` (the next-step button, as a click does),
//! `expect:<key>=<value>` (the next state line must say so; a miss prints
//! `TASKS expect_failed`), `dump` and `quit`. Before it ends the check
//! prints `TASKS failed=<misses>`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Entity, Focusable as _, Keystroke, Window};

use crate::composer_view::ComposerView;
use crate::feed_view::FeedView;

/// Keys a `key:` step may press.
pub const KEYS: [&str; 11] = [
    "ctrl-t", "up", "down", "enter", "escape", "tab", "right", "f6", "shift-f6", "space", "left",
];

/// Frames the check waits for the feed's rows before its first step.
const LOAD_FRAMES: u32 = 1_200;

/// Frames between two steps, so what a step did is drawn.
const SETTLE_FRAMES: u32 = 3;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TasksStep {
    /// Let frames pass.
    Wait(u32),
    /// Focus into the message field.
    Focus,
    /// Insert text into the field.
    Type(String),
    /// Empty the field.
    Clear,
    /// Press keys (one of [`KEYS`]).
    Key(&'static str),
    /// Press the next-step button.
    ClickNext,
    /// The state line must hold `key=value`.
    Expect(String, String),
    /// Print the state line.
    Dump,
    /// Print the state line and close the window.
    Quit,
}

impl TasksStep {
    /// Parses `step,step,…`; `None` names the first step that does not
    /// parse.
    pub fn parse_chain(chain: &str) -> Result<Vec<Self>, String> {
        chain
            .split(',')
            .filter(|step| !step.is_empty())
            .map(|step| Self::parse(step).ok_or_else(|| step.to_owned()))
            .collect()
    }

    fn parse(step: &str) -> Option<Self> {
        Some(match step {
            "focus" => Self::Focus,
            "clear" => Self::Clear,
            "click:next" => Self::ClickNext,
            "dump" => Self::Dump,
            "quit" => Self::Quit,
            _ => {
                let (name, arg) = step.split_once(':')?;
                match name {
                    "wait" => Self::Wait(arg.parse().ok()?),
                    "type" => Self::Type(arg.to_owned()),
                    "key" => Self::Key(KEYS.iter().copied().find(|keys| *keys == arg)?),
                    "expect" => {
                        let (key, value) = arg.split_once('=')?;
                        Self::Expect(key.to_owned(), value.to_owned())
                    }
                    _ => return None,
                }
            }
        })
    }

    /// The step without its text: the log carries counts only.
    fn name(&self) -> String {
        match self {
            Self::Type(text) => format!("type({})", text.chars().count()),
            other => format!("{other:?}"),
        }
    }
}

struct State {
    steps: Vec<TasksStep>,
    next: usize,
    wait: u32,
    started: bool,
    loading_frames: u32,
    composer: Option<Entity<ComposerView>>,
    expects: Vec<(String, String)>,
    failed: u32,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct TasksProbe(Rc<RefCell<State>>);

impl TasksProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<TasksStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            wait: SETTLE_FRAMES * 10,
            started: false,
            loading_frames: 0,
            composer: None,
            expects: Vec::new(),
            failed: 0,
        })))
    }

    /// The message field the steps type into.
    pub fn with_composer(self, composer: Entity<ComposerView>) -> Self {
        self.0.borrow_mut().composer = Some(composer);
        self
    }

    /// Starts once; later calls do nothing.
    pub fn start(&self, feed: Entity<FeedView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(feed, window);
    }

    fn schedule(&self, feed: Entity<FeedView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(feed, window, cx));
    }

    fn tick(&self, feed: Entity<FeedView>, window: &mut Window, cx: &mut App) {
        feed.update(cx, |_, cx| cx.notify());
        let (step, composer) = {
            let mut state = self.0.borrow_mut();
            // The first step waits for the feed's rows, a while at most.
            let loading = state.next == 0
                && state.loading_frames < LOAD_FRAMES
                && feed.read(cx).model().feed().is_empty();
            let step = if loading {
                state.loading_frames += 1;
                None
            } else if state.wait > 0 {
                state.wait -= 1;
                None
            } else {
                state.steps.get(state.next).cloned()
            };
            (step, state.composer.clone())
        };
        let Some(composer) = composer else {
            println!("TASKS note=\"no message field\"");
            self.finish();
            cx.quit();
            return;
        };
        let Some(step) = step else {
            let done = {
                let state = self.0.borrow();
                state.next >= state.steps.len() && state.wait == 0
            };
            if done {
                self.finish();
                return;
            }
            self.schedule(feed, window);
            return;
        };
        match &step {
            TasksStep::Focus => {
                composer.update(cx, |view, cx| view.take_focus(window, cx));
            }
            TasksStep::Type(text) => {
                composer.update(cx, |view, cx| view.type_text(text, window, cx));
            }
            TasksStep::Clear => composer.update(cx, |view, cx| view.clear(window, cx)),
            TasksStep::Key(keys) => {
                if let Ok(keystroke) = Keystroke::parse(keys) {
                    window.dispatch_keystroke(keystroke, cx);
                }
            }
            TasksStep::ClickNext => {
                let shown = feed.read(cx).tasks().button_shown();
                if shown {
                    super::accept(&feed, &composer, false, window, cx);
                } else {
                    println!("TASKS note=\"no next-step button to press\"");
                }
            }
            TasksStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            TasksStep::Wait(_) | TasksStep::Dump | TasksStep::Quit => {}
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                TasksStep::Wait(frames) => frames,
                TasksStep::Expect(..) => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(step, TasksStep::Wait(_) | TasksStep::Expect(..)) {
            let line = report(&feed, &composer, window, cx);
            println!("TASKS step={} {line}", step.name());
            self.check(&line);
        }
        if step == TasksStep::Quit {
            self.finish();
            cx.quit();
            return;
        }
        self.schedule(feed, window);
    }

    fn check(&self, line: &str) {
        let mut state = self.0.borrow_mut();
        for (key, want) in std::mem::take(&mut state.expects) {
            let got = crate::composer_view::probe::field_of(line, &key).unwrap_or("<none>");
            if got != want {
                state.failed += 1;
                println!("TASKS expect_failed key={key} want={want} got={got}");
            }
        }
    }

    fn finish(&self) {
        let mut state = self.0.borrow_mut();
        let unchecked = std::mem::take(&mut state.expects).len() as u32;
        state.failed += unchecked;
        println!("TASKS failed={}", state.failed);
        println!("TASKS done");
    }
}

/// The state in one line: counts and states, no text.
pub fn report(
    feed: &Entity<FeedView>,
    composer: &Entity<ComposerView>,
    window: &Window,
    cx: &App,
) -> String {
    let view = feed.read(cx);
    let panel = view.tasks();
    let list = panel.list();
    let (build, builds) = panel.build_stats();
    let suggestion = super::current_suggestion(view);
    let field = composer.read(cx);
    let field_chars = field.input().read(cx).value().chars().count();
    let focus = if field.has_focus(window, cx) {
        "field"
    } else if panel.has_focus(window) {
        "tasks"
    } else if view.focus_handle(cx).contains_focused(window, cx) {
        "feed"
    } else {
        "other"
    };
    let current = list
        .current()
        .map_or(0, |task| task.doing().chars().count());
    format!(
        "strip={}/{} shows={} open={} cursor={} incomplete={} current_chars={} suggestion={} \
         suggestion_chars={} button={} field_chars={} sent={} focus={focus} feed_cursor={} \
         feed_rows={} feed_phase={:?} build_us={} builds={builds}",
        list.done(),
        list.len(),
        panel.shows(),
        panel.is_open(),
        panel.cursor(),
        list.is_incomplete(),
        current,
        suggestion.is_some(),
        suggestion.as_ref().map_or(0, |text| text.chars().count()),
        panel.button_shown(),
        field_chars,
        field.sent_count(),
        view.cursor_row()
            .map_or_else(|| "-".to_owned(), |row| row.to_string()),
        view.model().feed().len(),
        view.model().phase(),
        build.as_micros(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_of_steps_parses() {
        let steps = TasksStep::parse_chain(
            "wait:5,focus,key:tab,key:ctrl-t,click:next,type:привет,expect:strip=3/7,dump,quit",
        );
        assert_eq!(steps.map(|steps| steps.len()), Ok(9), "every step is known");
        assert!(TasksStep::parse_chain("fly").is_err());
        assert!(TasksStep::parse_chain("expect:nothing").is_err());
    }

    #[test]
    fn the_log_names_no_typed_text() {
        assert_eq!(TasksStep::Type("секрет".to_owned()).name(), "type(6)");
    }
}
