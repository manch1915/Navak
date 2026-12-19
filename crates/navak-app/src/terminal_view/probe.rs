//! A check of the terminal panel without live input (`navak-app
//! --term-act=…`).
//!
//! Once a session shows in front, the steps run one after another and a
//! `TERM` line after each says what the panel shows: open or not, focus,
//! tabs, the shell in front, its size, `seq`, scrollback, what waits. The
//! screen's text never goes into the line; `has=<text>` is checked against
//! it inside the window.
//!
//! Steps: `key:<keys>` (a real keystroke through the window, one of
//! [`KEYS`]), `type:<text>` (each character as a keystroke; `+` stands for
//! a space, as the chain is one argument), `new:<cmd|powershell|pwsh>`,
//! `resize:<cols>x<rows>` (the size the panel would measure), `paste:<text>`
//! (`+` a space, `/` a line break), `reopen`, `say:<word>`,
//! `expect:<key>=<value>`, `until:<key>=<value>` (at most [`UNTIL_FRAMES`]
//! frames), `wait:<frames>`, `dump` and `quit`. A miss prints
//! `TERM expect_failed`; before it ends the check prints `TERM failed=<n>`
//! and `TERM done`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Entity, Keystroke, Modifiers, Window};
use navak_ipc::TerminalShell;

use super::TerminalView;
use crate::switches_view::probe::field_of;
use crate::terminal::text::line_text;

/// Keys a `key:` step may press.
pub const KEYS: [&str; 22] = [
    "ctrl-`",
    "enter",
    "escape",
    "tab",
    "backspace",
    "up",
    "down",
    "left",
    "right",
    "f6",
    "ctrl-c",
    "ctrl-v",
    "ctrl-k",
    "ctrl-shift-c",
    "ctrl-shift-m",
    "ctrl-shift-t",
    "ctrl-shift-w",
    "ctrl-shift-pagedown",
    "ctrl-shift-pageup",
    "shift-pageup",
    "shift-pagedown",
    "ctrl-shift-end",
];

/// The most frames an `until:` step waits.
pub const UNTIL_FRAMES: u32 = 3_000;

const SETTLE_FRAMES: u32 = 6;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermStep {
    /// Press keys (one of [`KEYS`]).
    Key(&'static str),
    /// Type characters.
    Type(String),
    /// A new terminal with this shell.
    New(TerminalShell),
    /// The panel measures this size.
    Resize(u16, u16),
    /// Paste this text.
    Paste(String),
    /// «Open again».
    Reopen,
    /// Print a word for the test.
    Say(String),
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

fn spaced(text: &str) -> String {
    text.replace('+', " ")
}

impl TermStep {
    /// Parses `key:ctrl-\`,until:tabs=1`; the error names the first bad
    /// step, counted from 1.
    pub fn parse_chain(chain: &str) -> Result<Vec<Self>, ChainError> {
        chain
            .split(',')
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
            ("dump", None) => Self::Dump,
            ("quit", None) => Self::Quit,
            ("reopen", None) => Self::Reopen,
            ("key", Some(keys)) => Self::Key(KEYS.into_iter().find(|k| *k == keys)?),
            ("type", Some(text)) if !text.is_empty() => Self::Type(spaced(text)),
            ("paste", Some(text)) if !text.is_empty() => {
                Self::Paste(spaced(text).replace('/', "\n"))
            }
            ("new", Some(shell)) => Self::New(match shell {
                "cmd" => TerminalShell::Cmd,
                "powershell" => TerminalShell::Powershell,
                "pwsh" => TerminalShell::Pwsh,
                _ => return None,
            }),
            ("resize", Some(size)) => {
                let (cols, rows) = size.split_once('x')?;
                Self::Resize(cols.parse().ok()?, rows.parse().ok()?)
            }
            ("say", Some(word)) if !word.is_empty() => Self::Say(word.to_owned()),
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

/// The keystroke a typed character makes, as the platform would give it.
pub fn keystroke_for(ch: char) -> Keystroke {
    let text = ch.to_string();
    let key = match ch {
        ' ' => "space".to_owned(),
        _ => ch.to_lowercase().collect(),
    };
    Keystroke {
        modifiers: Modifiers {
            shift: ch.is_uppercase(),
            ..Modifiers::default()
        },
        key,
        key_char: Some(text),
    }
}

/// The text of the rows shown, one line per row.
pub fn screen_text(view: &TerminalView) -> String {
    let Some(tab) = view.model.active() else {
        return String::new();
    };
    tab.visible()
        .filter_map(|line| tab.screen.line_at(line))
        .map(|line| line_text(line).text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether the view holds `key=want`: `has` looks in the screen's text,
/// other keys in `line`.
pub fn holds(view: &TerminalView, line: &str, key: &str, want: &str) -> bool {
    if key == "has" {
        return screen_text(view).contains(want);
    }
    if key == "lacks" {
        return !screen_text(view).contains(want);
    }
    field_of(line, key) == Some(want)
}

struct State {
    steps: Vec<TermStep>,
    next: usize,
    wait: u32,
    started: bool,
    until: Option<(String, String, u32)>,
    expects: Vec<(String, String)>,
    failed: u32,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct TermProbe(Rc<RefCell<State>>);

impl TermProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<TermStep>) -> Self {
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

    /// Starts once a session shows; later calls do nothing.
    pub fn start(&self, view: Entity<TerminalView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(view, window);
    }

    fn schedule(&self, view: Entity<TerminalView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(view, window, cx));
    }

    fn tick(&self, view: Entity<TerminalView>, window: &mut Window, cx: &mut App) {
        view.update(cx, |_, cx| cx.notify());
        if view.read(cx).model.session().is_none() {
            // Not before a session shows in front.
            self.schedule(view, window);
            return;
        }
        let until = self.0.borrow_mut().until.take();
        if let Some((key, want, frames)) = until {
            let line = report(&view, window, cx);
            if holds(view.read(cx), &line, &key, &want) {
                println!("TERM step=until({key}={want}) frames={frames} {line}");
                self.check(&view, &line, cx);
            } else if frames >= UNTIL_FRAMES {
                println!("TERM expect_failed until {key} want={want} {line}");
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
            TermStep::Key(keys) => match Keystroke::parse(keys) {
                Ok(keystroke) => {
                    window.dispatch_keystroke(keystroke, cx);
                }
                Err(error) => println!("TERM note=\"bad keys {keys}: {error}\""),
            },
            TermStep::Type(text) => {
                for ch in text.chars() {
                    window.dispatch_keystroke(keystroke_for(ch), cx);
                }
            }
            TermStep::New(shell) => {
                let shell = *shell;
                view.update(cx, |this, cx| this.new_terminal(Some(shell), window, cx));
            }
            TermStep::Resize(cols, rows) => {
                let (cols, rows) = (*cols, *rows);
                view.update(cx, |this, cx| {
                    this.pinned_size = true;
                    this.set_size(cols, rows, cx);
                });
            }
            TermStep::Paste(text) => {
                let text = text.clone();
                view.update(cx, |this, cx| this.paste_text(&text, cx));
            }
            TermStep::Reopen => view.update(cx, |this, cx| this.reopen(window, cx)),
            TermStep::Say(word) => println!("TERM say={word}"),
            TermStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            TermStep::Until(key, value) => {
                self.0.borrow_mut().until = Some((key.clone(), value.clone(), 0));
            }
            TermStep::Wait(_) | TermStep::Dump | TermStep::Quit => {}
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                TermStep::Wait(frames) => frames,
                TermStep::Expect(..) | TermStep::Until(..) | TermStep::Say(_) => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(
            step,
            TermStep::Wait(_) | TermStep::Expect(..) | TermStep::Until(..) | TermStep::Say(_)
        ) {
            let line = report(&view, window, cx);
            let name = match &step {
                TermStep::Type(_) => "Type".to_owned(),
                TermStep::Paste(_) => "Paste".to_owned(),
                other => format!("{other:?}").replace(' ', ""),
            };
            println!("TERM step={name} {line}");
            self.check(&view, &line, cx);
        }
        if step == TermStep::Quit {
            self.finish();
            cx.quit();
            return;
        }
        self.schedule(view, window);
    }

    fn check(&self, view: &Entity<TerminalView>, line: &str, cx: &App) {
        let mut state = self.0.borrow_mut();
        for (key, want) in std::mem::take(&mut state.expects) {
            if !holds(view.read(cx), line, &key, &want) {
                state.failed += 1;
                println!("TERM expect_failed key={key} want={want}");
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
        println!("TERM failed={}", state.failed);
        println!("TERM done");
    }
}

/// The state in one line: counts and words only.
pub fn report(view: &Entity<TerminalView>, window: &Window, cx: &App) -> String {
    let this = view.read(cx);
    let model = &this.model;
    let focus = if this.grid_focus.is_focused(window) {
        "grid"
    } else if this.focus_handle.contains_focused(window, cx) {
        "panel"
    } else {
        "other"
    };
    let tab = model.active();
    let shell = tab.map_or("-", |tab| match tab.shell {
        navak_ipc::TerminalShell::Cmd => "cmd",
        navak_ipc::TerminalShell::Powershell => "powershell",
        navak_ipc::TerminalShell::Pwsh => "pwsh",
        navak_ipc::TerminalShell::Other => "other",
    });
    let exited = tab
        .and_then(|tab| tab.exit_code)
        .map_or_else(|| "-".to_owned(), |code| code.to_string());
    let notice = match model.notice() {
        None => "-",
        Some(crate::terminal::Notice::Limit) => "limit",
        Some(crate::terminal::Notice::Failed(_)) => "failed",
        Some(crate::terminal::Notice::Gone) => "gone",
        Some(crate::terminal::Notice::PasteTooLarge) => "paste-too-large",
        Some(crate::terminal::Notice::InputDropped) => "input-dropped",
    };
    format!(
        "open={} focus={focus} tabs={} active={} shell={shell} sub={} based={} exited={exited} \
         cols={} rows={} size={} seq={} history={} scroll={} unsent={} notice={notice} paste={} \
         link={} marking={} selected={} built={}",
        model.is_open(),
        model.tabs().len(),
        model.active_index(),
        tab.is_some_and(|tab| tab.subscribed()),
        tab.is_some_and(|tab| tab.screen.is_based()),
        tab.map_or(0, |tab| tab.screen.cols()),
        tab.map_or(0, |tab| tab.screen.rows()),
        model
            .size()
            .map_or_else(|| "-".to_owned(), |(c, r)| format!("{c}x{r}")),
        tab.map_or(0, |tab| tab.screen.seq()),
        tab.map_or(0, |tab| tab.screen.history_len()),
        tab.map_or(0, |tab| tab.scroll_back),
        tab.map_or(0, |tab| tab.unsent()),
        model.pending_paste().map_or(0, |paste| paste.lines),
        model.pending_link().is_some(),
        model.marking(),
        model.selected_text().map_or(0, |text| text.chars().count()),
        this.rows.built(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_parses_and_a_bad_step_is_named() {
        let steps = TermStep::parse_chain(
            "key:ctrl-`,until:tabs=1,new:cmd,type:echo+hi,key:enter,until:has=hi,resize:100x30,\
             paste:a/b,reopen,say:x,expect:open=true,wait:3,dump,quit",
        )
        .expect("the chain parses");
        assert_eq!(steps.len(), 14);
        assert_eq!(steps[2], TermStep::New(TerminalShell::Cmd));
        assert_eq!(steps[3], TermStep::Type("echo hi".to_owned()));
        assert_eq!(steps[6], TermStep::Resize(100, 30));
        assert_eq!(steps[7], TermStep::Paste("a\nb".to_owned()));
        assert_eq!(
            TermStep::parse_chain("key:enter,key:ctrl-q"),
            Err(ChainError(2))
        );
        assert_eq!(TermStep::parse_chain("new:bash"), Err(ChainError(1)));
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }

    #[test]
    fn a_typed_character_carries_what_it_types() {
        let upper = keystroke_for('Ф');
        assert_eq!(upper.key_char.as_deref(), Some("Ф"));
        assert!(upper.modifiers.shift);
        assert_eq!(keystroke_for(' ').key, "space");
    }
}
