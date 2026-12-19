//! A check of the changes panel without live input (`navak-app
//! --changes-act=…`).
//!
//! Once a session shows in front, the steps run one after another and a
//! `CHANGES` line after each says what the panel shows: the tab, focus, the
//! files and the one in front, the rows and the cursor, the mark of the
//! hunk under it, the comments, the notice, the branch and the index.
//! File contents and messages never go into the line.
//!
//! Steps: `key:<keys>` (a real keystroke through the window's keymap, one
//! of [`KEYS`]), `remove` (the palette's «Убрать worktree»),
//! `comment:<text>` (types into the comment being written
//! and presses `Enter`), `message:<text>` (puts the commit message),
//! `expect:<key>=<value>`, `until:<key>=<value>` (at most
//! [`UNTIL_FRAMES`] frames), `wait:<frames>`, `dump` and `quit`. A miss
//! prints `CHANGES expect_failed`; before it ends the check prints
//! `CHANGES failed=<misses>` and `CHANGES done`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Entity, Focusable as _, Keystroke, Window};
use navak_core::model::HunkMark;
use navak_ipc::DiffTarget;

use super::ChangesView;
use crate::changes::worktrees::Removal;
use crate::changes::{Notice, Tab};
use crate::switches_view::probe::field_of;

/// Keys a `key:` step may press.
pub const KEYS: [&str; 24] = [
    "ctrl-alt-d",
    "ctrl-alt-c",
    "up",
    "down",
    "alt-up",
    "alt-down",
    "n",
    "p",
    "a",
    "shift-a",
    "x",
    "shift-x",
    "c",
    "delete",
    "ctrl-enter",
    "s",
    "r",
    "tab",
    "escape",
    "enter",
    "b",
    "m",
    "v",
    "u",
];

/// The most frames an `until:` step waits: git on a debug engine takes a
/// while.
pub const UNTIL_FRAMES: u32 = 1_500;

const SETTLE_FRAMES: u32 = 6;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangesStep {
    /// Press keys (one of [`KEYS`]).
    Key(&'static str),
    /// Write a comment and press `Enter`.
    Comment(String),
    /// Put the commit message and focus it.
    Message(String),
    /// The next state line must hold `key=value`.
    Expect(String, String),
    /// Frames pass until a state line holds `key=value`.
    Until(String, String),
    /// Let frames pass.
    Wait(u32),
    /// Starts removing the worktree of the session in front, as the
    /// palette's command does.
    Remove,
    /// Print the state.
    Dump,
    /// Close the window.
    Quit,
}

/// A chain with a step that is not one; names its place only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("step {0} is not a known step")]
pub struct ChainError(pub usize);

impl ChangesStep {
    /// Parses `key:ctrl-alt-d,until:files=1,key:a`; the error names the
    /// first bad step, counted from 1.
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
            ("remove", None) => Self::Remove,
            ("quit", None) => Self::Quit,
            ("key", Some(keys)) => Self::Key(KEYS.into_iter().find(|k| *k == keys)?),
            ("comment", Some(text)) => Self::Comment(text.to_owned()),
            ("message", Some(text)) => Self::Message(text.to_owned()),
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

struct State {
    steps: Vec<ChangesStep>,
    next: usize,
    wait: u32,
    started: bool,
    until: Option<(String, String, u32)>,
    expects: Vec<(String, String)>,
    failed: u32,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct ChangesProbe(Rc<RefCell<State>>);

impl ChangesProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<ChangesStep>) -> Self {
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
    pub fn start(&self, view: Entity<ChangesView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(view, window);
    }

    fn schedule(&self, view: Entity<ChangesView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(view, window, cx));
    }

    fn tick(&self, view: Entity<ChangesView>, window: &mut Window, cx: &mut App) {
        view.update(cx, |_, cx| cx.notify());
        let until = self.0.borrow_mut().until.take();
        if let Some((key, want, frames)) = until {
            let line = report(&view, window, cx);
            let got = field_of(&line, &key).unwrap_or("<none>").to_owned();
            if got == want {
                println!("CHANGES step=until({key}={want}) frames={frames} {line}");
                self.check(&line);
            } else if frames >= UNTIL_FRAMES {
                println!("CHANGES expect_failed until {key} want={want} got={got} {line}");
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
            ChangesStep::Key(keys) => match Keystroke::parse(keys) {
                Ok(keystroke) => {
                    window.dispatch_keystroke(keystroke, cx);
                }
                Err(error) => println!("CHANGES note=\"bad keys {keys}: {error}\""),
            },
            ChangesStep::Comment(text) => {
                let input = view.read(cx).comment.clone();
                input.update(cx, |input, cx| input.set_value(text.clone(), window, cx));
                match Keystroke::parse("enter") {
                    Ok(keystroke) => {
                        window.dispatch_keystroke(keystroke, cx);
                    }
                    Err(error) => println!("CHANGES note=\"bad keys enter: {error}\""),
                }
            }
            ChangesStep::Message(text) => {
                let input = view.read(cx).message.clone();
                input.update(cx, |input, cx| {
                    input.set_value(text.clone(), window, cx);
                    input.focus(window, cx);
                });
            }
            ChangesStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            ChangesStep::Until(key, value) => {
                self.0.borrow_mut().until = Some((key.clone(), value.clone(), 0));
            }
            ChangesStep::Remove => {
                view.update(cx, |this, cx| this.start_removal(window, cx));
            }
            ChangesStep::Wait(_) | ChangesStep::Dump | ChangesStep::Quit => {}
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                ChangesStep::Wait(frames) => frames,
                ChangesStep::Expect(..) | ChangesStep::Until(..) => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(
            step,
            ChangesStep::Wait(_) | ChangesStep::Expect(..) | ChangesStep::Until(..)
        ) {
            let line = report(&view, window, cx);
            let name = match &step {
                ChangesStep::Comment(_) => "Comment".to_owned(),
                ChangesStep::Message(_) => "Message".to_owned(),
                other => format!("{other:?}").replace(' ', ""),
            };
            println!("CHANGES step={name} {line}");
            self.check(&line);
        }
        if step == ChangesStep::Quit {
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
                println!("CHANGES expect_failed key={key} want={want} got={got}");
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
        println!("CHANGES failed={}", state.failed);
        println!("CHANGES done");
    }
}

/// A word for the notice, without its text.
pub fn notice_word(notice: Option<&Notice>) -> &'static str {
    match notice {
        None => "-",
        Some(Notice::Refused(_)) => "refused",
        Some(Notice::Git(..)) => "git",
        Some(Notice::Changed) => "changed",
        Some(Notice::ConfirmReject(_)) => "confirm",
        Some(Notice::RejectUnstagedOnly) => "unstaged-only",
        Some(Notice::WholeFileOnly) => "whole-file",
        Some(Notice::Busy) => "busy",
        Some(Notice::Sent(_)) => "sent",
        Some(Notice::SendUnknown) => "send-unknown",
        Some(Notice::TooManyComments) => "too-many",
        Some(Notice::CommentTooLong) => "too-long",
        Some(Notice::Committed(_)) => "committed",
        Some(Notice::EmptyMessage) => "empty-message",
        Some(Notice::NothingStaged) => "nothing-staged",
        Some(Notice::Switched(_)) => "switched",
        Some(Notice::BranchCreated(_)) => "branch-created",
        Some(Notice::SwitchDirty(_)) => "switch-dirty",
        Some(Notice::AgentWorking) => "agent-working",
        Some(Notice::NoWorktree) => "no-worktree",
    }
}

/// The state in one line: counts, words and paths only.
pub fn report(view: &Entity<ChangesView>, window: &Window, cx: &App) -> String {
    let this = view.read(cx);
    let model = &this.model;
    let open = match (model.is_open(), model.tab()) {
        (false, _) => "-",
        (true, Tab::Diff) => "diff",
        (true, Tab::Git) => "git",
    };
    let focus = if this.list_focus.is_focused(window) {
        "diff"
    } else if this.git_focus.is_focused(window) {
        "branches"
    } else if this.removal_focus.is_focused(window) {
        "removal"
    } else if this.comment.read(cx).focus_handle(cx).is_focused(window) {
        "comment"
    } else if this.focus_handle.contains_focused(window, cx) {
        "panel"
    } else {
        "other"
    };
    let files = model
        .diff()
        .map_or_else(|| "-".to_owned(), |d| d.files.len().to_string());
    let file = model
        .file()
        .map_or_else(|| "-".to_owned(), |f| f.path.replace(' ', "_"));
    let row = model
        .rows()
        .get(model.cursor())
        .map_or("-", |row| match row.kind {
            crate::changes::RowKind::Hunk => "hunk",
            crate::changes::RowKind::Context => "context",
            crate::changes::RowKind::Added => "added",
            crate::changes::RowKind::Removed => "removed",
            crate::changes::RowKind::Comment(_) => "comment",
            crate::changes::RowKind::Composing => "composing",
            crate::changes::RowKind::Note => "note",
        });
    let mark = match model.cursor_hunk().and_then(|h| h.mark) {
        None => "-",
        Some(HunkMark::Accepted) => "accepted",
        Some(HunkMark::Rejected) => "rejected",
    };
    let target = match model.target() {
        DiffTarget::Staged => "staged",
        _ => "unstaged",
    };
    let removal = match this.worktrees.removal() {
        None => "-",
        Some(Removal::Checking { .. }) => "checking",
        Some(Removal::Report { .. }) if this.worktrees.force_armed() => "armed",
        Some(r @ Removal::Report { .. }) if r.unclean() => "unclean",
        Some(Removal::Report { .. }) => "clean",
        Some(Removal::Removing { .. }) => "removing",
        Some(Removal::Done { .. }) => "done",
        Some(Removal::Failed(_)) => "failed",
    };
    format!(
        "open={open} focus={focus} target={target} files={files} file={file} rows={} \
         cursor={} row={row} mark={mark} armed={} comments={} composing={} notice={} \
         head={} staged={} dirty={} branches={} worktrees={} removal={removal}",
        model.rows().len(),
        model.cursor(),
        model.armed().is_some(),
        model.comments().len(),
        model.composing().is_some(),
        notice_word(model.notice()),
        model.head().unwrap_or("-"),
        model.staged(),
        model.dirty(),
        model.branches().map_or(0, |b| b.branches.len()),
        this.worktrees.list().len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_parses_and_a_bad_step_is_named() {
        let steps = ChangesStep::parse_chain(
            "key:ctrl-alt-d,until:files=1,key:a,comment:fix this,message:feat: x,expect:mark=accepted,wait:3,dump,quit",
        )
        .expect("the chain parses");
        assert_eq!(steps.len(), 9);
        assert_eq!(steps[3], ChangesStep::Comment("fix this".to_owned()));
        assert_eq!(steps[4], ChangesStep::Message("feat: x".to_owned()));
        assert_eq!(
            ChangesStep::parse_chain("key:a,key:ctrl-q"),
            Err(ChainError(2))
        );
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }
}
