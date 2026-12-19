//! A check of the switches without live input (`navak-app --switches-act=…`).
//!
//! Once a session is open (`--act=pick:<title>` opens one) and its settings
//! are read, the steps run one after another, and a `SWITCH` line after each
//! says what the switches show: the open menu and its highlighted row, each
//! switch's value and note, the change on its way, whether the agent is
//! fixed, and where focus is. No message text is printed.
//!
//! Steps: `focus` (focus into the message field), `type:<text>` (into the
//! field; `\,` is a comma), `key:<keys>` (a real keystroke through the
//! window's keymap, one of [`KEYS`]), `row:<value>` (the pointer over the
//! open menu's row of that value), `expect:<key>=<value>`,
//! `until:<key>=<value>` (at most [`UNTIL_FRAMES`] frames), `wait:<frames>`,
//! `dump` and `quit`. A miss prints `SWITCH expect_failed`; before it ends
//! the check prints `SWITCH failed=<misses>` and `SWITCH done`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Entity, Focusable as _, Keystroke, Window};

use super::SwitchesView;
use crate::composer_view::ComposerView;
use crate::switches::{Field, LabelValue, Note, RowKind, Switch};

/// Keys a `key:` step may press.
pub const KEYS: [&str; 11] = [
    "ctrl-shift-g",
    "ctrl-shift-l",
    "ctrl-shift-e",
    "ctrl-shift-m",
    "ctrl-shift-s",
    "up",
    "down",
    "enter",
    "space",
    "escape",
    "f6",
];

/// The most frames an `until:` step waits.
pub const UNTIL_FRAMES: u32 = 600;

const SETTLE_FRAMES: u32 = 6;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitchStep {
    /// Focus into the message field.
    Focus,
    /// Insert text into the field.
    Type(String),
    /// Press keys (one of [`KEYS`]).
    Key(&'static str),
    /// The pointer over the row of this value.
    Row(String),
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

impl SwitchStep {
    /// Parses `focus,key:ctrl-shift-m,row:plan,key:enter,until:mode=plan`;
    /// the error names the first bad step, counted from 1.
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
            ("row", Some(value)) => Self::Row(value.to_owned()),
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
    steps: Vec<SwitchStep>,
    next: usize,
    wait: u32,
    started: bool,
    until: Option<(String, String, u32)>,
    expects: Vec<(String, String)>,
    failed: u32,
    composer: Option<Entity<ComposerView>>,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct SwitchesProbe(Rc<RefCell<State>>);

impl SwitchesProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<SwitchStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            wait: SETTLE_FRAMES * 4,
            started: false,
            until: None,
            expects: Vec::new(),
            failed: 0,
            composer: None,
        })))
    }

    /// The message field the `focus` and `type:` steps act on.
    pub fn with_composer(self, composer: Entity<ComposerView>) -> Self {
        self.0.borrow_mut().composer = Some(composer);
        self
    }

    /// Starts once; later calls do nothing.
    pub fn start(&self, view: Entity<SwitchesView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(view, window);
    }

    fn schedule(&self, view: Entity<SwitchesView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(view, window, cx));
    }

    fn tick(&self, view: Entity<SwitchesView>, window: &mut Window, cx: &mut App) {
        view.update(cx, |_, cx| cx.notify());
        let until = self.0.borrow_mut().until.take();
        if let Some((key, want, frames)) = until {
            let line = self.report(&view, window, cx);
            let got = field_of(&line, &key).unwrap_or("<none>").to_owned();
            if got == want {
                println!("SWITCH step=until({key}={want}) frames={frames} {line}");
                self.check(&line);
            } else if frames >= UNTIL_FRAMES {
                println!("SWITCH expect_failed until {key} want={want} got={got} {line}");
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
        let composer = self.0.borrow().composer.clone();
        match &step {
            SwitchStep::Focus => {
                if let Some(composer) = &composer {
                    composer.update(cx, |composer, cx| composer.take_focus(window, cx));
                }
            }
            SwitchStep::Type(text) => {
                if let Some(composer) = &composer {
                    composer.update(cx, |composer, cx| composer.type_text(text, window, cx));
                }
            }
            SwitchStep::Key(keys) => match Keystroke::parse(keys) {
                Ok(keystroke) => {
                    window.dispatch_keystroke(keystroke, cx);
                }
                Err(error) => println!("SWITCH note=\"bad keys {keys}: {error}\""),
            },
            SwitchStep::Row(value) => {
                let found = view.update(cx, |this, cx| {
                    let index = this.model.menu().and_then(|menu| {
                        menu.rows()
                            .iter()
                            .position(|row| row_value(&row.kind).as_deref() == Some(value))
                    });
                    if let Some(index) = index {
                        this.model.select_row(index);
                        cx.notify();
                    }
                    index.is_some()
                });
                if !found {
                    println!("SWITCH expect_failed row={value}");
                    self.0.borrow_mut().failed += 1;
                }
            }
            SwitchStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            SwitchStep::Until(key, value) => {
                self.0.borrow_mut().until = Some((key.clone(), value.clone(), 0));
            }
            SwitchStep::Wait(_) | SwitchStep::Dump | SwitchStep::Quit => {}
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                SwitchStep::Wait(frames) => frames,
                SwitchStep::Expect(..) | SwitchStep::Until(..) => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(
            step,
            SwitchStep::Wait(_) | SwitchStep::Expect(..) | SwitchStep::Until(..)
        ) {
            let line = self.report(&view, window, cx);
            println!("SWITCH step={} {line}", step_name(&step));
            self.check(&line);
        }
        if step == SwitchStep::Quit {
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
                println!("SWITCH expect_failed key={key} want={want} got={got}");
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
        println!("SWITCH failed={}", state.failed);
        println!("SWITCH done");
    }

    fn report(&self, view: &Entity<SwitchesView>, window: &Window, cx: &mut App) -> String {
        let composer = self.0.borrow().composer.clone();
        let in_field = composer
            .as_ref()
            .is_some_and(|composer| composer.read(cx).has_focus(window, cx));
        let sent = composer
            .as_ref()
            .map_or(0, |composer| composer.read(cx).sent_count());
        report(view, window, cx, in_field, sent)
    }
}

/// The value a `row:` step names a row by.
pub fn row_value(kind: &RowKind) -> Option<String> {
    match kind {
        RowKind::Heading(_) => None,
        RowKind::Provider { id, .. } => Some(format!("provider:{id}")),
        RowKind::Agent(agent) => Some(format!("{agent:?}").to_lowercase()),
        RowKind::Model { value, .. } => Some(value.clone()),
        RowKind::Effort(level) => Some(format!("effort:{level}")),
        RowKind::Mode(mode) => Some(mode.clone()),
        RowKind::Profile { name, .. } => Some(format!("mcp:{name}")),
    }
}

/// The value of `key` in a `key=value` state line.
pub fn field_of<'l>(line: &'l str, key: &str) -> Option<&'l str> {
    line.split(' ')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
}

fn step_name(step: &SwitchStep) -> String {
    match step {
        SwitchStep::Type(text) => format!("type({})", text.chars().count()),
        other => format!("{other:?}").replace(' ', ""),
    }
}

fn note_word(note: Option<&Note>) -> String {
    note.map_or_else(
        || "-".to_owned(),
        |note| format!("{note:?}").replace([' ', '"'], ""),
    )
}

fn switch_word(switch: Switch) -> &'static str {
    match switch {
        Switch::Agent => "agent",
        Switch::Model => "model",
        Switch::Mode => "mode",
        Switch::Mcp => "mcp",
    }
}

/// The state in one line: values, notes and the menu, no message text.
pub fn report(
    view: &Entity<SwitchesView>,
    window: &Window,
    cx: &App,
    in_field: bool,
    sent: u64,
) -> String {
    let this = view.read(cx);
    let model = &this.model;
    let in_menu = this.focus_handle(cx).is_focused(window);
    let menu = model.menu();
    let (menu_word, selected, armed, status, cost, rows) = match menu {
        Some(menu) => (
            switch_word(menu.switch()),
            menu.selected()
                .and_then(|i| menu.rows().get(i))
                .and_then(|row| row_value(&row.kind))
                .unwrap_or_else(|| "-".to_owned()),
            menu.armed().is_some(),
            format!("{:?}", menu.status()).to_lowercase(),
            menu.cost_warning(),
            menu.rows()
                .iter()
                .filter_map(|row| {
                    let value = row_value(&row.kind)?;
                    let mark = match (row.current, row.blocked) {
                        (_, Some(blocked)) => format!("!{blocked:?}"),
                        (true, None) => "*".to_owned(),
                        (false, None) => String::new(),
                    };
                    Some(format!("{value}{mark}"))
                })
                .collect::<Vec<_>>()
                .join("/"),
        ),
        None => (
            "-",
            "-".to_owned(),
            false,
            "-".to_owned(),
            false,
            "-".to_owned(),
        ),
    };
    let stored = model.stored();
    let value = |v: Option<&String>| v.cloned().unwrap_or_else(|| "-".to_owned());
    let agent = match model.label(Switch::Agent).value {
        LabelValue::Agent(agent) => format!("{agent:?}").to_lowercase(),
        _ => "-".to_owned(),
    };
    let pending = model.pending().map_or("-", |p| match p.field {
        Field::Model => "model",
        Field::Effort => "effort",
        Field::Mode => "mode",
        Field::Mcp => "mcp",
    });
    let focus = if in_menu {
        "menu"
    } else if in_field {
        "field"
    } else {
        "other"
    };
    format!(
        "menu={menu_word} selected={selected} armed={armed} status={status} cost={cost} rows={rows} \
         agent={agent} agent_locked={} model={} effort={} mode={} mcp={} pending={pending} \
         note_model={} note_mode={} note_mcp={} started={} focus={focus} sent={sent}          shown={} full_access={} sandbox={}",
        model.label(Switch::Agent).locked,
        value(stored.model.as_ref()),
        value(stored.effort.as_ref()),
        model.mode(),
        value(stored.mcp_profile.as_ref()),
        note_word(model.label(Switch::Model).note.as_ref()),
        note_word(model.label(Switch::Mode).note.as_ref()),
        note_word(model.label(Switch::Mcp).note.as_ref()),
        model.started(),
        model.shown().len(),
        model.full_access(),
        model.sandbox_not_ready(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_of_steps_parses() {
        assert_eq!(
            SwitchStep::parse_chain("focus,key:ctrl-shift-m,row:plan,until:mode=plan,wait:2,quit"),
            Ok(vec![
                SwitchStep::Focus,
                SwitchStep::Key("ctrl-shift-m"),
                SwitchStep::Row("plan".to_owned()),
                SwitchStep::Until("mode".to_owned(), "plan".to_owned()),
                SwitchStep::Wait(2),
                SwitchStep::Quit,
            ])
        );
        assert_eq!(SwitchStep::parse_chain("key:ctrl-x"), Err(ChainError(1)));
    }

    #[test]
    fn every_key_a_step_presses_parses_and_the_opening_keys_are_the_tables() {
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
        for entry in crate::switches::keys::KEYS {
            assert!(KEYS.contains(&entry.keys), "{}", entry.keys);
        }
    }
}
