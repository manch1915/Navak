//! A check of the split window without live input
//! (`navak-app --split-act=…`, `scripts/split-check.ps1`).
//!
//! Once the session list is in and the saved layout is back, the steps run
//! one after another and a `SPLIT` line after each says what the window
//! shows: the panes, the one in front, the session ids, each card's
//! request, the answers each pane gave and the ones held back. Steps:
//! `pick:<part of a title>` (select a session, as a click on its row),
//! `beside:<part of a title>` (open it beside, as `Alt+click`),
//! `beside-next` (the first listed session no pane shows), `key:<keys>` (a
//! real keystroke through the window's keymap), `focus:<n>` (`Alt+n`),
//! `leave` (`Ctrl+Shift+\`, out of the split),
//! `force:<n>` (press "allow" on the card of pane `n` from code, whatever
//! has the focus: the window must hold it back unless pane `n` is in
//! front), `palette:<command id>` (`Ctrl+K`, then that command chosen),
//! `drag:<share>` (move the first row's divider to a share of the width),
//! `sleep:<ms>`, `wait:<frames>`, `until:<key>=<value>` (wait until the
//! state says so), `expect:<key>=<value>` (the next state line must say
//! so), `dump` and `quit`. Before it ends the check prints
//! `SPLIT failed=<misses>`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{App, Entity, Keystroke, Window};

use crate::requests::answer::PermissionChoice;
use crate::window::MainWindow;

/// Frames before the first step: the feeds of a restored layout open.
const SETTLE_FRAMES: u32 = 30;
/// Frames an `until` step waits at most.
const UNTIL_FRAMES: u32 = 600;
/// Frames the window lives after `quit`: the layout's write finishes.
const QUIT_FRAMES: u32 = 20;

/// One step of the check.
#[derive(Clone, Debug, PartialEq)]
pub enum SplitStep {
    /// Select the session whose title holds this.
    Pick(String),
    /// Open the session whose title holds this beside the others.
    Beside(String),
    /// Open the first listed session no pane shows beside the others.
    BesideNext,
    /// Press keys through the window.
    Key(String),
    /// "Allow" on the card of pane `n` (1-based), from code.
    Force(usize),
    /// The palette, then the command with this id among those it shows.
    Palette(String),
    /// Choose the command with this id in the open palette.
    PalettePick(String),
    /// The first row's divider to this share of the width.
    Drag(f32),
    /// Let real time pass.
    Sleep(u64),
    /// Let frames pass.
    Wait(u32),
    /// Wait until the state line holds `key=value`.
    Until(String, String),
    /// The next state line must hold `key=value`.
    Expect(String, String),
    /// Print the state.
    Dump,
    /// Close the window.
    Quit,
}

impl SplitStep {
    /// Parses a comma-separated chain; `\,` is a comma inside a step.
    ///
    /// # Errors
    /// The number of the first step that is not one.
    pub fn parse_chain(chain: &str) -> Result<Vec<Self>, String> {
        let mut steps = Vec::new();
        for (n, part) in split_steps(chain).iter().enumerate() {
            steps.push(Self::parse(part).ok_or_else(|| format!("step {} is unknown", n + 1))?);
        }
        Ok(steps)
    }

    fn parse(step: &str) -> Option<Self> {
        let (name, arg) = match step.split_once(':') {
            Some((name, arg)) => (name, Some(arg)),
            None => (step, None),
        };
        let pair = |arg: &str| {
            arg.split_once('=')
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
        };
        Some(match (name, arg) {
            ("pick", Some(text)) => Self::Pick(text.to_owned()),
            ("beside", Some(text)) => Self::Beside(text.to_owned()),
            ("beside-next", None) => Self::BesideNext,
            // `Ctrl+Shift+\`, which a chain cannot spell before a comma.
            ("leave", None) => Self::Key(super::LEAVE_SPLIT_KEYS.to_owned()),
            ("key", Some(keys)) => Self::Key(keys.to_owned()),
            ("focus", Some(n)) => {
                let n: usize = n.parse().ok()?;
                (1..=4)
                    .contains(&n)
                    .then(|| Self::Key(format!("alt-{n}")))?
            }
            ("force", Some(n)) => Self::Force(n.parse().ok().filter(|n| (1..=4).contains(n))?),
            ("palette", Some(id)) => Self::Palette(id.to_owned()),
            ("drag", Some(share)) => Self::Drag(share.parse().ok()?),
            ("sleep", Some(ms)) => Self::Sleep(ms.parse().ok()?),
            ("wait", Some(frames)) => Self::Wait(frames.parse().ok()?),
            ("until", Some(arg)) => {
                let (key, value) = pair(arg)?;
                Self::Until(key, value)
            }
            ("expect", Some(arg)) => {
                let (key, value) = pair(arg)?;
                Self::Expect(key, value)
            }
            ("dump", None) => Self::Dump,
            ("quit", None) => Self::Quit,
            _ => return None,
        })
    }

    /// The step's name for the state line, without typed text.
    fn name(&self) -> String {
        match self {
            Self::Pick(_) => "pick".to_owned(),
            Self::Beside(_) => "beside".to_owned(),
            Self::BesideNext => "beside-next".to_owned(),
            Self::Key(keys) => format!("key({keys})"),
            Self::Force(n) => format!("force({n})"),
            Self::Palette(id) | Self::PalettePick(id) => format!("palette({id})"),
            Self::Drag(share) => format!("drag({share})"),
            Self::Sleep(ms) => format!("sleep({ms})"),
            Self::Wait(frames) => format!("wait({frames})"),
            Self::Until(key, value) => format!("until({key}={value})"),
            Self::Expect(key, value) => format!("expect({key}={value})"),
            Self::Dump => "dump".to_owned(),
            Self::Quit => "quit".to_owned(),
        }
    }
}

fn split_steps(chain: &str) -> Vec<String> {
    let mut steps = Vec::new();
    let mut current = String::new();
    let mut chars = chain.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&',') => {
                current.push(',');
                chars.next();
            }
            ',' => steps.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        steps.push(current);
    }
    steps
}

struct State {
    steps: Vec<SplitStep>,
    next: usize,
    wait: u32,
    sleep_until: Option<Instant>,
    started: bool,
    until: Option<(String, String, u32)>,
    expects: Vec<(String, String)>,
    failed: u32,
    quitting: Option<u32>,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct SplitProbe(Rc<RefCell<State>>);

impl SplitProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<SplitStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            wait: SETTLE_FRAMES,
            sleep_until: None,
            started: false,
            until: None,
            expects: Vec::new(),
            failed: 0,
            quitting: None,
        })))
    }

    /// Starts once; later calls do nothing.
    pub fn start(&self, main: Entity<MainWindow>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        println!("SPLIT started");
        self.schedule(main, window);
    }

    fn schedule(&self, main: Entity<MainWindow>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(main, window, cx));
    }

    fn tick(&self, main: Entity<MainWindow>, window: &mut Window, cx: &mut App) {
        // Keep frames coming while the check runs.
        main.update(cx, |_, cx| cx.notify());
        if self.0.borrow().quitting == Some(0) {
            let failed = self.0.borrow().failed;
            println!("SPLIT failed={failed}");
            cx.quit();
            return;
        }
        if let Some(left) = self.0.borrow_mut().quitting.as_mut() {
            *left -= 1;
            self.schedule(main, window);
            return;
        }
        let until = self.0.borrow_mut().until.take();
        if let Some((key, want, frames)) = until {
            let line = report(&main, window, cx);
            let got = field_of(&line, &key).unwrap_or("<none>").to_owned();
            if got == want {
                println!("SPLIT step=until({key}={want}) frames={frames} {line}");
                self.check(&line);
            } else if frames >= UNTIL_FRAMES {
                println!("SPLIT expect_failed until {key} want={want} got={got} {line}");
                self.0.borrow_mut().failed += 1;
            } else {
                self.0.borrow_mut().until = Some((key, want, frames + 1));
            }
            self.schedule(main, window);
            return;
        }
        let step = {
            let mut state = self.0.borrow_mut();
            if state.wait > 0 {
                state.wait -= 1;
                None
            } else if state.sleep_until.is_some_and(|at| Instant::now() < at) {
                None
            } else {
                state.sleep_until = None;
                let step = state.steps.get(state.next).cloned();
                state.next += 1;
                step
            }
        };
        let Some(step) = step else {
            let done = {
                let state = self.0.borrow();
                state.next > state.steps.len() && state.wait == 0 && state.sleep_until.is_none()
            };
            if done {
                self.0.borrow_mut().quitting = Some(QUIT_FRAMES);
            }
            self.schedule(main, window);
            return;
        };
        let mut note = String::new();
        match &step {
            SplitStep::Pick(text) => {
                let sidebar = main.read(cx).sidebar().clone();
                let found = sidebar.update(cx, |sidebar, cx| sidebar.pick(text, window, cx));
                if !found {
                    note = " note=not_found".to_owned();
                }
            }
            SplitStep::Beside(text) => {
                let id = main
                    .read(cx)
                    .sidebar()
                    .read(cx)
                    .shown_sessions()
                    .into_iter()
                    .find(|summary| summary.title.contains(text.as_str()))
                    .map(|summary| summary.id.clone());
                match id {
                    Some(id) => {
                        main.update(cx, |this, cx| this.open_beside_for_check(id, window, cx))
                    }
                    None => note = " note=not_found".to_owned(),
                }
            }
            SplitStep::BesideNext => {
                let id = {
                    let this = main.read(cx);
                    this.sidebar()
                        .read(cx)
                        .shown_sessions()
                        .into_iter()
                        .map(|summary| summary.id.clone())
                        .find(|id| this.layout().position_of(id).is_none())
                };
                match id {
                    Some(id) => {
                        main.update(cx, |this, cx| this.open_beside_for_check(id, window, cx))
                    }
                    None => note = " note=not_found".to_owned(),
                }
            }
            SplitStep::Key(keys) => {
                let parsed = Keystroke::parse_with_os(keys, gpui_kit::OperatingSystem::Windows)
                    .map_err(|error| error.to_string());
                match parsed {
                    Ok(keystroke) => {
                        window.dispatch_keystroke(keystroke, cx);
                    }
                    Err(error) => note = format!(" note=\"bad keys: {error}\""),
                }
            }
            SplitStep::Force(n) => {
                let requests = {
                    let this = main.read(cx);
                    this.panes_in_order()
                        .get(n - 1)
                        .map(|pane| pane.requests.clone())
                };
                match requests {
                    Some(requests) => {
                        let pressed = requests.update(cx, |requests, cx| {
                            requests.answer_permission(
                                &PermissionChoice::AllowOnce,
                                false,
                                window,
                                cx,
                            )
                        });
                        note = format!(" pressed={pressed}");
                    }
                    None => note = " note=no_pane".to_owned(),
                }
            }
            SplitStep::Palette(id) => {
                if let Ok(keystroke) = Keystroke::parse("ctrl-k") {
                    window.dispatch_keystroke(keystroke, cx);
                }
                // "split" is among the search words of every split command
                // in both languages.
                let palette = main.read(cx).palette().clone();
                palette.update(cx, |palette, cx| palette.set_query("split", window, cx));
                // The ranking runs in the background: the choice comes a
                // little later, from the step after.
                let mut state = self.0.borrow_mut();
                let at = state.next;
                state.steps.insert(at, SplitStep::PalettePick(id.clone()));
                state.steps.insert(at, SplitStep::Sleep(300));
            }
            SplitStep::PalettePick(id) => {
                let palette = main.read(cx).palette().clone();
                let picked = palette.update(cx, |palette, cx| {
                    crate::palette_view::probe::pick(
                        palette,
                        |choice| matches!(choice, crate::commands::model::Choice::Command(c) if c == id),
                        window,
                        cx,
                    )
                });
                if !picked {
                    note = " note=not_in_palette".to_owned();
                }
            }
            SplitStep::Drag(share) => {
                main.update(cx, |this, cx| this.set_share(Some(0), *share, cx));
            }
            SplitStep::Sleep(ms) => {
                self.0.borrow_mut().sleep_until = Some(Instant::now() + Duration::from_millis(*ms));
            }
            SplitStep::Wait(frames) => self.0.borrow_mut().wait = *frames,
            SplitStep::Until(key, value) => {
                self.0.borrow_mut().until = Some((key.clone(), value.clone(), 0));
                self.schedule(main, window);
                return;
            }
            SplitStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
                self.schedule(main, window);
                return;
            }
            SplitStep::Dump => {}
            SplitStep::Quit => {
                let line = report(&main, window, cx);
                println!("SPLIT step=quit {line}");
                self.check(&line);
                self.0.borrow_mut().quitting = Some(QUIT_FRAMES);
                self.schedule(main, window);
                return;
            }
        }
        // A few frames for the step to land before the state is read; a
        // `wait` step keeps its own, longer pause (a picture is taken then).
        {
            let mut state = self.0.borrow_mut();
            state.wait = frames_after_step(state.wait);
        }
        let this = self.clone();
        let name = step.name();
        window.on_next_frame(move |window, cx| {
            let line = report(&main, window, cx);
            println!("SPLIT step={name}{note} {line}");
            this.check(&line);
            this.schedule(main, window);
        });
    }

    fn check(&self, line: &str) {
        let expects = std::mem::take(&mut self.0.borrow_mut().expects);
        for (key, want) in expects {
            let got = field_of(line, &key).unwrap_or("<none>");
            if got != want {
                println!("SPLIT expect_failed {key} want={want} got={got}");
                self.0.borrow_mut().failed += 1;
            }
        }
    }
}

/// Frames the check waits after a step: a few for the step to land, or
/// the step's own wait when it asked for more.
fn frames_after_step(asked: u32) -> u32 {
    asked.max(STEP_FRAMES)
}

/// Frames a step gets to land before the state is read.
const STEP_FRAMES: u32 = 3;

/// The value of `key=` in a state line.
fn field_of<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split(' ')
        .find_map(|field| field.strip_prefix(key)?.strip_prefix('='))
}

/// The state line: ids, counts and states, never typed text.
fn report(main: &Entity<MainWindow>, window: &Window, cx: &App) -> String {
    let this = main.read(cx);
    let layout = this.layout();
    let panes = this.panes_in_order();
    let join = |values: Vec<String>| values.join("|");
    let sessions = join(
        layout
            .panes()
            .iter()
            .map(|pane| {
                pane.session
                    .as_ref()
                    .map_or("-".to_owned(), |id| id.0.clone())
            })
            .collect(),
    );
    let cards = join(
        panes
            .iter()
            .map(|pane| {
                let requests = pane.requests.read(cx);
                requests
                    .session()
                    .and_then(|session| requests.model().current(session))
                    .map_or("-".to_owned(), |entry| entry.request.id.0.clone())
            })
            .collect(),
    );
    let answered = join(
        panes
            .iter()
            .map(|pane| pane.requests.read(cx).answered().to_string())
            .collect(),
    );
    let feeds = join(
        panes
            .iter()
            .map(|pane| pane.feed.read(cx).model().feed().len().to_string())
            .collect(),
    );
    let background = panes
        .iter()
        .filter(|pane| pane.feed.read(cx).is_background())
        .count();
    let shares = layout.shares();
    format!(
        "panes={} focus={} front_slot={} sessions={sessions} cards={cards} answered={answered} held_back={} rows={feeds} background={background} keys={} top={:.2} left={:.2}",
        layout.len(),
        layout.focus() + 1,
        layout.focused_slot(),
        this.answers_held_back(),
        this.focus_name(window, cx),
        shares.top,
        shares.left[0],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_parse_and_bad_ones_are_named_by_place() {
        let steps =
            SplitStep::parse_chain("pick:a\\,b,beside-next,focus:2,force:1,until:panes=2,quit");
        assert_eq!(
            steps,
            Ok(vec![
                SplitStep::Pick("a,b".to_owned()),
                SplitStep::BesideNext,
                SplitStep::Key("alt-2".to_owned()),
                SplitStep::Force(1),
                SplitStep::Until("panes".to_owned(), "2".to_owned()),
                SplitStep::Quit,
            ])
        );
        let error = SplitStep::parse_chain("pick:секрет,focus:9")
            .err()
            .unwrap_or_default();
        assert!(error.contains('2') && !error.contains("секрет"), "{error}");
    }

    #[test]
    fn a_wait_step_is_not_cut_short_by_the_pause_after_it() {
        // `wait:240` holds the window for a picture; the pause every step
        // gets must not shorten it to three frames.
        assert_eq!(frames_after_step(240), 240);
        assert_eq!(frames_after_step(0), STEP_FRAMES);
    }

    #[test]
    fn a_field_is_read_from_the_state_line() {
        let line = "panes=2 focus=1 sessions=a|b";
        assert_eq!(field_of(line, "focus"), Some("1"));
        assert_eq!(field_of(line, "sessions"), Some("a|b"));
        assert_eq!(field_of(line, "cards"), None);
    }
}
