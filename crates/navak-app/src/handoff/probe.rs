//! A check of the handoff without live input (`navak-app
//! --handoff-act=…`).
//!
//! Once a session shows in front, the steps run one after another and a
//! `HANDOFF` line after each says where the handoff is: the step, the
//! agents and their availability, whether a create is under way or
//! unanswered, the problem, and the front session's agent and the title of
//! the session it was handed over from. The summary's text never goes into
//! the line, only its length.
//!
//! Steps: `key:<keys>` (one of [`KEYS`]), `agent:<claude|codex>` (the
//! palette's choice), `edit:<text>` (appended to the summary),
//! `confirm` (the button; pressed again each frame while the dialog is
//! too fresh to take it), `twice` (the button twice in one frame),
//! `expect:<key>=<value>`, `until:<key>=<value>`, `wait:<frames>`, `dump`
//! and `quit`. Ends with `HANDOFF failed=<misses>` and `HANDOFF done`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Entity, Keystroke, WeakEntity, Window};
use navak_core::model::AgentKind;

use super::view::HandoffView;
use super::{Problem, Step};
use crate::new_session::{Availability, Missing};
use crate::switches_view::probe::field_of;
use crate::window::MainWindow;

/// Keys a `key:` step may press.
pub const KEYS: [&str; 3] = ["ctrl-alt-t", "ctrl-enter", "escape"];

/// The most frames an `until:` or `confirm` step waits.
pub const UNTIL_FRAMES: u32 = 1_500;

const SETTLE_FRAMES: u32 = 6;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffStep {
    /// Press keys.
    Key(&'static str),
    /// The palette chooses this agent.
    Agent(AgentKind),
    /// Text appended to the summary.
    Edit(String),
    /// The button, until it takes.
    Confirm,
    /// The button twice at once.
    Twice,
    /// The next line must hold `key=value`.
    Expect(String, String),
    /// Frames pass until a line holds `key=value`.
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

impl HandoffStep {
    /// Parses `key:ctrl-alt-t,agent:codex,confirm`; the error names the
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
            ("quit", None) => Self::Quit,
            ("confirm", None) => Self::Confirm,
            ("twice", None) => Self::Twice,
            ("key", Some(keys)) => Self::Key(KEYS.into_iter().find(|k| *k == keys)?),
            ("agent", Some("claude")) => Self::Agent(AgentKind::Claude),
            ("agent", Some("codex")) => Self::Agent(AgentKind::Codex),
            ("edit", Some(text)) => Self::Edit(text.to_owned()),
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
    steps: Vec<HandoffStep>,
    next: usize,
    wait: u32,
    started: bool,
    until: Option<(String, String, u32)>,
    confirming: Option<u32>,
    expects: Vec<(String, String)>,
    failed: u32,
    main: WeakEntity<MainWindow>,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct HandoffProbe(Rc<RefCell<State>>);

impl HandoffProbe {
    /// A check of `steps` on the window `main`.
    pub fn new(steps: Vec<HandoffStep>, main: WeakEntity<MainWindow>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            wait: SETTLE_FRAMES * 4,
            started: false,
            until: None,
            confirming: None,
            expects: Vec::new(),
            failed: 0,
            main,
        })))
    }

    /// Starts once; later calls do nothing.
    pub fn start(&self, view: Entity<HandoffView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(view, window);
    }

    fn schedule(&self, view: Entity<HandoffView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(view, window, cx));
    }

    fn main(&self) -> Option<Entity<MainWindow>> {
        self.0.borrow().main.upgrade()
    }

    fn tick(&self, view: Entity<HandoffView>, window: &mut Window, cx: &mut App) {
        view.update(cx, |_, cx| cx.notify());
        let Some(main) = self.main() else {
            return;
        };
        // Nothing runs until a session shows in front.
        if main.read(cx).layout().focused().session.is_none() {
            self.schedule(view, window);
            return;
        }
        // Taken first: the borrow must end before the steps below borrow.
        let confirming = self.0.borrow_mut().confirming.take();
        if let Some(frames) = confirming {
            let before = view.read(cx).model.sending();
            view.update(cx, |this, cx| this.confirm(false, cx));
            let took = !before && view.read(cx).model.sending();
            let line = report(&view, &main, cx);
            if took || !view.read(cx).model.dialog_open() {
                println!("HANDOFF step=Confirm frames={frames} {line}");
                self.check(&line);
            } else if frames >= UNTIL_FRAMES {
                println!("HANDOFF expect_failed confirm {line}");
                self.0.borrow_mut().failed += 1;
            } else {
                self.0.borrow_mut().confirming = Some(frames + 1);
            }
            self.schedule(view, window);
            return;
        }
        let until = self.0.borrow_mut().until.take();
        if let Some((key, want, frames)) = until {
            let line = report(&view, &main, cx);
            let got = field_of(&line, &key).unwrap_or("<none>").to_owned();
            if got == want {
                println!("HANDOFF step=until({key}={want}) frames={frames} {line}");
                self.check(&line);
            } else if frames >= UNTIL_FRAMES {
                println!("HANDOFF expect_failed until {key} want={want} got={got} {line}");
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
            HandoffStep::Key(keys) => match Keystroke::parse(keys) {
                Ok(keystroke) => {
                    window.dispatch_keystroke(keystroke, cx);
                }
                Err(error) => println!("HANDOFF note=\"bad keys {keys}: {error}\""),
            },
            HandoffStep::Agent(agent) => {
                let agent = *agent;
                main.update(cx, |main, cx| {
                    let palette = main.palette().clone();
                    palette.update(cx, |palette, cx| palette.close(window, cx));
                    main.handoff_agent(agent, window, cx);
                });
            }
            HandoffStep::Edit(text) => {
                let input = view.read(cx).text.clone();
                input.update(cx, |input, cx| {
                    let value = format!("{}{text}", input.value());
                    input.set_value(value, window, cx);
                });
            }
            HandoffStep::Confirm => {
                self.0.borrow_mut().confirming = Some(0);
            }
            HandoffStep::Twice => {
                view.update(cx, |this, cx| {
                    this.confirm(false, cx);
                    this.confirm(false, cx);
                });
            }
            HandoffStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            HandoffStep::Until(key, value) => {
                self.0.borrow_mut().until = Some((key.clone(), value.clone(), 0));
            }
            HandoffStep::Wait(_) | HandoffStep::Dump | HandoffStep::Quit => {}
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                HandoffStep::Wait(frames) => frames,
                HandoffStep::Expect(..) | HandoffStep::Until(..) | HandoffStep::Confirm => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(
            step,
            HandoffStep::Wait(_)
                | HandoffStep::Expect(..)
                | HandoffStep::Until(..)
                | HandoffStep::Confirm
        ) {
            let line = report(&view, &main, cx);
            let name = match &step {
                HandoffStep::Edit(_) => "Edit".to_owned(),
                other => format!("{other:?}").replace(' ', ""),
            };
            println!("HANDOFF step={name} {line}");
            self.check(&line);
        }
        if step == HandoffStep::Quit {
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
                println!("HANDOFF expect_failed key={key} want={want} got={got}");
            }
        }
    }

    fn finish(&self) {
        let mut state = self.0.borrow_mut();
        let unchecked = std::mem::take(&mut state.expects).len() as u32;
        state.failed += unchecked;
        if state.until.take().is_some() || state.confirming.take().is_some() {
            state.failed += 1;
        }
        println!("HANDOFF failed={}", state.failed);
        println!("HANDOFF done");
    }
}

fn agent_word(agent: AgentKind) -> &'static str {
    agent.as_str()
}

fn word(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_whitespace() || ch == '=' {
                '_'
            } else {
                ch
            }
        })
        .collect()
}

/// The state in one line.
pub fn report(view: &Entity<HandoffView>, main: &Entity<MainWindow>, cx: &App) -> String {
    let this = view.read(cx);
    let model = &this.model;
    let step = match model.step() {
        Step::Closed => "closed",
        Step::Agent { .. } => "agent",
        Step::Summary { .. } => "summary",
        Step::Preview(_) => "preview",
    };
    let agents: Vec<String> = model
        .agents()
        .iter()
        .map(|(agent, availability)| {
            let state = match availability {
                Availability::Checking => "checking",
                Availability::Ready => "ready",
                Availability::Missing(Missing::NotFound) => "not-found",
                Availability::Missing(_) => "missing",
            };
            format!("{}:{state}", agent_word(*agent))
        })
        .collect();
    let problem = match model.problem() {
        None => "-",
        Some(Problem::Preview(_)) => "preview",
        Some(Problem::Create(crate::engine::ActionError::Unknown)) => "unsure",
        Some(Problem::Create(_)) => "create",
        Some(Problem::Conflict) => "conflict",
        Some(Problem::Empty) => "empty",
        Some(Problem::TooLong) => "too-long",
    };
    let (redacted, length) = model.shown().map_or((0, 0), |shown| {
        (shown.preview.redacted, this.text.read(cx).value().len())
    });
    let main = main.read(cx);
    let front = main.layout().focused().session.clone();
    let sidebar = main.sidebar().read(cx);
    let front_agent = front
        .as_ref()
        .and_then(|id| sidebar.summary_of(id))
        .map_or("-", |summary| agent_word(summary.agent));
    let from = front
        .as_ref()
        .and_then(|id| main.handed_from_of(id, cx))
        .map_or_else(|| "-".to_owned(), |(_, title)| word(&title));
    format!(
        "step={step} agents={} sending={} unsure={} problem={problem} redacted={redacted} \
         length={length} front_agent={front_agent} from={from} secret={} checking={}",
        agents.join("|"),
        model.sending(),
        model.shown().is_some_and(|shown| shown.unsure),
        model.shown().is_some_and(|shown| shown.secret_like),
        model.shown().is_some_and(|shown| shown.checking.is_some()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_parses_and_a_bad_step_is_named() {
        let steps = HandoffStep::parse_chain(
            "key:ctrl-alt-t,until:step=agent,agent:codex,until:step=preview,edit: and more,twice,confirm,dump,quit",
        )
        .expect("the chain parses");
        assert_eq!(steps.len(), 9);
        assert_eq!(steps[2], HandoffStep::Agent(AgentKind::Codex));
        assert_eq!(steps[4], HandoffStep::Edit(" and more".to_owned()));
        assert_eq!(
            HandoffStep::parse_chain("confirm,agent:gemini"),
            Err(ChainError(2))
        );
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }
}
