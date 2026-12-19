//! A check of the message queue without live input
//! (`navak-app --queue-act=…`).
//!
//! Once a session is open (`--act=pick:<title>` opens one), the steps run
//! one after another, and a `QUEUE` line after each says what the queue
//! shows: card ids in order with their stages (`order=3S/5a`), the pause, the turn and its
//! stop, the selection, where focus is, and of the message field the
//! characters it holds (never the text) and the messages it sent.
//!
//! Steps: `focus` (focus into the message field), `type:<text>` (into the
//! card being edited, else into the field; `\,` is a comma), `key:<keys>` (a
//! real keystroke through the window's keymap, one of [`KEYS`]),
//! `expect:<key>=<value>` (the next state line must say so),
//! `until:<key>=<value>` (frames pass until a state line says so, at most
//! [`UNTIL_FRAMES`]; the engine answers between frames), `wait:<frames>`,
//! `dump` and `quit`. A miss prints `QUEUE expect_failed`; before it ends
//! the check prints `QUEUE failed=<misses>` and `QUEUE done`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Entity, Focusable as _, Keystroke, Window};

use super::QueueView;
use crate::composer::EnterDuringTurn;
use crate::queue::{Stage, Stop};

/// Keys a `key:` step may press.
pub const KEYS: [&str; 14] = [
    "enter",
    "shift-enter",
    "ctrl-enter",
    "escape",
    "up",
    "down",
    "ctrl-up",
    "alt-up",
    "alt-down",
    "delete",
    "f2",
    "ctrl-shift-enter",
    "alt-enter",
    "f6",
];

/// The most frames an `until:` step waits.
pub const UNTIL_FRAMES: u32 = 600;

/// Frames between steps, so layouts and answers settle.
const SETTLE_FRAMES: u32 = 6;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueStep {
    /// Focus into the message field.
    Focus,
    /// Insert text at the caret.
    Type(String),
    /// Press keys (one of [`KEYS`]).
    Key(&'static str),
    /// The next state line must hold `key=value`.
    Expect(String, String),
    /// Frames pass until a state line holds `key=value`.
    Until(String, String),
    /// Let frames pass.
    Wait(u32),
    /// Print the state.
    Dump,
    /// Close the window.
    Quit,
}

/// A chain with a step that is not one; names its place only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("step {0} is not a known step")]
pub struct ChainError(pub usize);

impl QueueStep {
    /// Parses `focus,type:привет,key:enter,until:cards=1`; the error names
    /// the first bad step, counted from 1.
    pub fn parse_chain(chain: &str) -> Result<Vec<Self>, ChainError> {
        split_steps(chain)
            .iter()
            .enumerate()
            .map(|(index, step)| Self::parse(step).ok_or(ChainError(index + 1)))
            .collect()
    }

    fn parse(step: &str) -> Option<Self> {
        let (name, value) = match step.split_once(':') {
            Some((name, value)) => (name, Some(value)),
            None => (step, None),
        };
        let pair = |pair: &str| {
            pair.split_once('=')
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
        };
        Some(match (name, value) {
            ("focus", None) => Self::Focus,
            ("dump", None) => Self::Dump,
            ("quit", None) => Self::Quit,
            ("type", Some(text)) => Self::Type(text.to_owned()),
            ("key", Some(keys)) => Self::Key(KEYS.into_iter().find(|k| *k == keys)?),
            ("expect", Some(p)) => {
                let (key, value) = pair(p)?;
                Self::Expect(key, value)
            }
            ("until", Some(p)) => {
                let (key, value) = pair(p)?;
                Self::Until(key, value)
            }
            ("wait", Some(n)) => Self::Wait(n.parse().ok()?),
            _ => return None,
        })
    }
}

/// Steps split on commas; `\,` is a comma inside a step.
fn split_steps(chain: &str) -> Vec<String> {
    let mut steps = vec![String::new()];
    let mut chars = chain.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&',') => {
                chars.next();
                if let Some(step) = steps.last_mut() {
                    step.push(',');
                }
            }
            ',' => steps.push(String::new()),
            c => {
                if let Some(step) = steps.last_mut() {
                    step.push(c);
                }
            }
        }
    }
    steps
}

struct State {
    steps: Vec<QueueStep>,
    next: usize,
    wait: u32,
    started: bool,
    /// The `until:` under way and the frames it has waited.
    until: Option<(String, String, u32)>,
    expects: Vec<(String, String)>,
    failed: u32,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct QueueProbe(Rc<RefCell<State>>);

impl QueueProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<QueueStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            wait: SETTLE_FRAMES * 4,
            started: false,
            until: None,
            expects: Vec::new(),
            failed: 0,
        })))
    }

    /// Starts once; later calls do nothing.
    pub fn start(&self, view: Entity<QueueView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(view, window);
    }

    fn schedule(&self, view: Entity<QueueView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(view, window, cx));
    }

    fn tick(&self, view: Entity<QueueView>, window: &mut Window, cx: &mut App) {
        // Keeps frames coming while the check runs.
        view.update(cx, |_, cx| cx.notify());
        let until = self.0.borrow_mut().until.take();
        if let Some((key, want, frames)) = until {
            let line = report(&view, window, cx);
            let got = field_of(&line, &key).unwrap_or("<none>").to_owned();
            if got == want {
                println!("QUEUE step=until({key}={want}) frames={frames} {line}");
                self.check(&line);
            } else if frames >= UNTIL_FRAMES {
                println!("QUEUE expect_failed until {key} want={want} got={got} {line}");
                self.0.borrow_mut().failed += 1;
            } else {
                self.0.borrow_mut().until = Some((key, want, frames + 1));
            }
            self.schedule(view, window);
            return;
        }
        let step = {
            let mut state = self.0.borrow_mut();
            if state.wait > 0 {
                state.wait -= 1;
                None
            } else {
                state.steps.get(state.next).cloned()
            }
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
            self.schedule(view, window);
            return;
        };
        match &step {
            QueueStep::Focus => {
                let composer = view.read(cx).composer.clone();
                composer.update(cx, |composer, cx| composer.take_focus(window, cx));
            }
            QueueStep::Type(text) => {
                let editing = view.read(cx).editing().map(|(_, input)| input.clone());
                match editing {
                    Some(input) => input.update(cx, |input, cx| {
                        input.insert(text.clone(), window, cx);
                    }),
                    None => {
                        let composer = view.read(cx).composer.clone();
                        composer.update(cx, |composer, cx| composer.type_text(text, window, cx));
                    }
                }
            }
            QueueStep::Key(keys) => match Keystroke::parse(keys) {
                Ok(keystroke) => {
                    window.dispatch_keystroke(keystroke, cx);
                }
                Err(error) => println!("QUEUE note=\"bad keys {keys}: {error}\""),
            },
            QueueStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            QueueStep::Until(key, value) => {
                self.0.borrow_mut().until = Some((key.clone(), value.clone(), 0));
            }
            QueueStep::Wait(_) | QueueStep::Dump | QueueStep::Quit => {}
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                QueueStep::Wait(frames) => frames,
                QueueStep::Expect(..) | QueueStep::Until(..) => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(
            step,
            QueueStep::Wait(_) | QueueStep::Expect(..) | QueueStep::Until(..)
        ) {
            let line = report(&view, window, cx);
            println!("QUEUE step={} {line}", step_name(&step));
            self.check(&line);
        }
        if step == QueueStep::Quit {
            self.finish();
            cx.quit();
            return;
        }
        self.schedule(view, window);
    }

    fn check(&self, line: &str) {
        let mut state = self.0.borrow_mut();
        for (key, want) in std::mem::take(&mut state.expects) {
            let got = field_of(line, &key).unwrap_or("<none>");
            if got != want {
                state.failed += 1;
                println!("QUEUE expect_failed key={key} want={want} got={got}");
            }
        }
    }

    fn finish(&self) {
        let mut state = self.0.borrow_mut();
        let unchecked = std::mem::take(&mut state.expects).len() as u32;
        state.failed += unchecked;
        if state.until.take().is_some() {
            state.failed += 1;
        }
        println!("QUEUE failed={}", state.failed);
        println!("QUEUE done");
    }
}

/// The value of `key` in a `key=value` state line.
pub fn field_of<'l>(line: &'l str, key: &str) -> Option<&'l str> {
    line.split(' ')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
}

fn step_name(step: &QueueStep) -> String {
    match step {
        QueueStep::Type(text) => format!("type({})", text.chars().count()),
        other => format!("{other:?}").replace(' ', ""),
    }
}

/// One letter per stage: `a` after the turn, `s` to steer, `S` steered.
fn stage_letter(stage: Stage) -> char {
    match stage {
        Stage::AfterTurn => 'a',
        Stage::Steer => 's',
        Stage::Steered => 'S',
    }
}

/// The state in one line: ids, counts and states, no text.
pub fn report(view: &Entity<QueueView>, window: &Window, cx: &mut App) -> String {
    let queue = view.read(cx);
    let board = queue.board();
    let composer = queue.composer.clone();
    let in_cards = queue.has_focus(window, cx);
    let editing = queue.editing().map(|(id, input)| (id, input.clone()));
    let order = board
        .cards()
        .iter()
        .map(|card| format!("{}{}", card.id.0, stage_letter(card.stage)))
        .collect::<Vec<_>>()
        .join("/");
    let selected = board
        .selected()
        .map_or_else(|| "-".to_owned(), |card| card.id.0.to_string());
    let selected_chars = board.selected().map_or(0, |card| card.text.chars().count());
    let stop = match board.stop_state() {
        None => "-",
        Some(Stop::Asked) => "asked",
        Some(Stop::Requested) => "requested",
        Some(Stop::TimedOut) => "timed_out",
    };
    let notice = board.notice().map_or_else(
        || "-".to_owned(),
        |notice| format!("{notice:?}").replace(' ', ""),
    );
    let line_head = format!(
        "cards={} order={} paused={} pause_strip={} turn={} stop={stop} selected={selected} selected_chars={selected_chars} editing={} notice={notice}",
        board.cards().len(),
        if order.is_empty() {
            "-".to_owned()
        } else {
            order
        },
        board.is_paused(),
        board.shows_pause(),
        board.has_turn(),
        editing
            .as_ref()
            .map_or_else(|| "-".to_owned(), |(id, _)| id.0.to_string()),
    );
    let in_edit = editing
        .as_ref()
        .is_some_and(|(_, input)| input.read(cx).focus_handle(cx).contains_focused(window, cx));
    let (in_field, chars, sent, mode) = composer.update(cx, |composer, cx| {
        let in_field = composer.has_focus(window, cx);
        let model = composer.model(cx);
        let chars = model.buffer().text().chars().count();
        let mode = match model.enter_during_turn() {
            EnterDuringTurn::Queue => "queue",
            EnterDuringTurn::Steer => "steer",
        };
        (in_field, chars, composer.sent_count(), mode)
    });
    let focus = if in_edit {
        "edit"
    } else if in_cards {
        "cards"
    } else if in_field {
        "field"
    } else {
        "other"
    };
    format!("{line_head} focus={focus} chars={chars} sent={sent} enter_mode={mode}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_of_steps_parses() {
        assert_eq!(
            QueueStep::parse_chain(
                "focus,type:a\\, b,key:ctrl-up,until:cards=2,expect:paused=true,wait:3,dump,quit"
            ),
            Ok(vec![
                QueueStep::Focus,
                QueueStep::Type("a, b".to_owned()),
                QueueStep::Key("ctrl-up"),
                QueueStep::Until("cards".to_owned(), "2".to_owned()),
                QueueStep::Expect("paused".to_owned(), "true".to_owned()),
                QueueStep::Wait(3),
                QueueStep::Dump,
                QueueStep::Quit,
            ])
        );
        assert_eq!(QueueStep::parse_chain("key:ctrl-x"), Err(ChainError(1)));
        assert_eq!(
            QueueStep::parse_chain("dump,until:cards"),
            Err(ChainError(2))
        );
    }

    #[test]
    fn every_key_a_step_presses_parses_as_a_keystroke() {
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }

    #[test]
    fn a_state_line_is_read_by_key() {
        let line = "cards=2 order=3a/2S selected_chars=6 selected=3";
        assert_eq!(field_of(line, "order"), Some("3a/2S"));
        assert_eq!(field_of(line, "selected"), Some("3"));
    }
}
