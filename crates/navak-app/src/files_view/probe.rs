//! A check of the files panel without live input (`navak-app
//! --files-act=…`).
//!
//! Once a session shows in front, the steps run one after another and a
//! `FILES` line after each says what the panel shows: tree or file, focus,
//! the rows and the cursor's name, the names shown, the directories
//! watched, and what the viewer shows. File contents never go into the line.
//!
//! Steps: `key:<keys>` (a real keystroke through the window's keymap, one
//! of [`KEYS`]), `search:<text>` (typed into the tree's quick search),
//! `say:<word>` (prints `FILES say=<word>`, for a test to act on),
//! `expect:<key>=<value>`, `until:<key>=<value>` (at most [`UNTIL_FRAMES`]
//! frames), `wait:<frames>`, `dump` and `quit`. The key `has` matches when
//! the names shown hold the value. A miss prints `FILES expect_failed`;
//! before it ends the check prints `FILES failed=<misses>` and `FILES done`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::{App, Entity, Keystroke, Window};

use super::FilesView;
use crate::files::viewer::Shown;
use crate::files::{Load, Row};
use crate::switches_view::probe::field_of;

/// Keys a `key:` step may press.
pub const KEYS: [&str; 14] = [
    "ctrl-alt-e",
    "up",
    "down",
    "left",
    "right",
    "enter",
    "escape",
    "pageup",
    "pagedown",
    "home",
    "end",
    "f5",
    "backspace",
    "ctrl-enter",
];

/// The most frames an `until:` step waits.
pub const UNTIL_FRAMES: u32 = 1_500;

const SETTLE_FRAMES: u32 = 6;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilesStep {
    /// Press keys (one of [`KEYS`]).
    Key(&'static str),
    /// Type into the quick search.
    Search(String),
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

impl FilesStep {
    /// Parses `key:ctrl-alt-e,until:has=src`; the error names the first bad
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
            ("key", Some(keys)) => Self::Key(KEYS.into_iter().find(|k| *k == keys)?),
            ("search", Some(text)) if !text.is_empty() => Self::Search(text.to_owned()),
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

/// Whether `line` holds `key=want`; `has` holds when the names shown
/// include `want`.
pub fn holds(line: &str, key: &str, want: &str) -> bool {
    if key == "has" {
        return field_of(line, "names").is_some_and(|names| names.split('|').any(|n| n == want));
    }
    field_of(line, key) == Some(want)
}

struct State {
    steps: Vec<FilesStep>,
    next: usize,
    wait: u32,
    started: bool,
    until: Option<(String, String, u32)>,
    expects: Vec<(String, String)>,
    failed: u32,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct FilesProbe(Rc<RefCell<State>>);

impl FilesProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<FilesStep>) -> Self {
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
    pub fn start(&self, view: Entity<FilesView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(view, window);
    }

    fn schedule(&self, view: Entity<FilesView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(view, window, cx));
    }

    fn tick(&self, view: Entity<FilesView>, window: &mut Window, cx: &mut App) {
        view.update(cx, |_, cx| cx.notify());
        let until = self.0.borrow_mut().until.take();
        if let Some((key, want, frames)) = until {
            let line = report(&view, window, cx);
            if holds(&line, &key, &want) {
                println!("FILES step=until({key}={want}) frames={frames} {line}");
                self.check(&line);
            } else if frames >= UNTIL_FRAMES {
                println!("FILES expect_failed until {key} want={want} {line}");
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
            FilesStep::Key(keys) => match Keystroke::parse(keys) {
                Ok(keystroke) => {
                    window.dispatch_keystroke(keystroke, cx);
                }
                Err(error) => println!("FILES note=\"bad keys {keys}: {error}\""),
            },
            FilesStep::Search(text) => {
                view.update(cx, |this, cx| {
                    for ch in text.chars() {
                        this.tree.type_ahead(&ch.to_string(), Instant::now());
                    }
                    this.keep_cursor_in_view();
                    cx.notify();
                });
            }
            FilesStep::Say(word) => println!("FILES say={word}"),
            FilesStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            FilesStep::Until(key, value) => {
                self.0.borrow_mut().until = Some((key.clone(), value.clone(), 0));
            }
            FilesStep::Wait(_) | FilesStep::Dump | FilesStep::Quit => {}
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                FilesStep::Wait(frames) => frames,
                FilesStep::Expect(..) | FilesStep::Until(..) | FilesStep::Say(_) => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(
            step,
            FilesStep::Wait(_) | FilesStep::Expect(..) | FilesStep::Until(..) | FilesStep::Say(_)
        ) {
            let line = report(&view, window, cx);
            let name = match &step {
                FilesStep::Search(_) => "Search".to_owned(),
                other => format!("{other:?}").replace(' ', ""),
            };
            println!("FILES step={name} {line}");
            self.check(&line);
        }
        if step == FilesStep::Quit {
            self.finish();
            cx.quit();
            return;
        }
        self.schedule(view, window);
    }

    fn check(&self, line: &str) {
        let mut state = self.0.borrow_mut();
        for (key, want) in std::mem::take(&mut state.expects) {
            if !holds(line, &key, &want) {
                state.failed += 1;
                println!("FILES expect_failed key={key} want={want}");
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
        println!("FILES failed={}", state.failed);
        println!("FILES done");
    }
}

/// A name fit for a field of the line: no spaces or separators.
fn word(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_whitespace() || ch == '|' || ch == '=' {
                '_'
            } else {
                ch
            }
        })
        .collect()
}

/// The state in one line: counts, words and names only.
pub fn report(view: &Entity<FilesView>, window: &Window, cx: &App) -> String {
    let this = view.read(cx);
    let tree = &this.tree;
    let open = match (tree.is_open(), this.viewer.is_open()) {
        (false, _) => "-",
        (true, false) => "tree",
        (true, true) => "viewer",
    };
    let focus = if this.tree_focus.is_focused(window) {
        "tree"
    } else if this.viewer_focus.is_focused(window) {
        "viewer"
    } else if this.focus_handle.contains_focused(window, cx) {
        "panel"
    } else {
        "other"
    };
    let name = tree
        .cursor_node()
        .map_or_else(|| "-".to_owned(), |node| word(&node.name));
    let names: Vec<String> = tree
        .rows()
        .iter()
        .take(60)
        .filter_map(|row| match row {
            Row::Node(id) => tree.node(*id).map(|node| word(&node.name)),
            _ => None,
        })
        .collect();
    let root = match tree.load_of(crate::files::ROOT) {
        Load::Idle => "idle",
        Load::Loading => "loading",
        Load::Failed(_) => "failed",
    };
    let viewer = match this.viewer.shown() {
        _ if !this.viewer.is_open() => "-",
        Shown::Loading => "loading",
        Shown::Text if this.viewer.reading() => "reading",
        Shown::Text => "text",
        Shown::Binary(_) => "binary",
        Shown::TooLarge => "too-large",
        Shown::Failed(_) => "failed",
    };
    format!(
        "open={open} focus={focus} rows={} cursor={} name={name} root={root} git={} watched={} \
         viewer={viewer} lines={} search={} names={}",
        tree.rows().len(),
        tree.cursor(),
        tree.has_git(),
        tree.watched().len(),
        this.viewer.line_count(),
        if tree.search().is_empty() {
            "-".to_owned()
        } else {
            word(tree.search())
        },
        if names.is_empty() {
            "-".to_owned()
        } else {
            names.join("|")
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_parses_and_a_bad_step_is_named() {
        let steps = FilesStep::parse_chain(
            "key:ctrl-alt-e,until:has=src,search:sr,say:watching,expect:open=tree,wait:3,dump,quit",
        )
        .expect("the chain parses");
        assert_eq!(steps.len(), 8);
        assert_eq!(steps[2], FilesStep::Search("sr".to_owned()));
        assert_eq!(steps[3], FilesStep::Say("watching".to_owned()));
        assert_eq!(
            FilesStep::parse_chain("key:up,key:ctrl-q"),
            Err(ChainError(2))
        );
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }

    #[test]
    fn has_looks_among_the_names() {
        let line = "open=tree names=src|README.md|new.txt watched=1";
        assert!(holds(line, "has", "new.txt"));
        assert!(!holds(line, "has", "new"));
        assert!(holds(line, "watched", "1"));
    }
}
