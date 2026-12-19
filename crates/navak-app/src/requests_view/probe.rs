//! A check of the request cards without live input
//! (`navak-app --requests-act=…`).
//!
//! Once a card shows (`--act=pick:<title>` opens a session with a request),
//! the steps run one after another and a `REQUESTS` line after each says
//! what the card shows (ids, counts and states, never typed text). Steps:
//! `pick:<part of a title>` (open another session), `focus:card|field`,
//! `type:<text>` (into the message field), `key:<keys>` (a real keystroke
//! through the window's keymap), `held:<keys>` (the card's key as a held
//! repeat), `click:<allow|session|always|deny|cancel>` (what the button
//! does), `reason:<text>` (the refusal's reason), `choose:<q>:<o>` (option
//! `o` of question `q`, added to a multiple choice), `other:<q>:<text>`
//! (free answer), `submit` (the questions' answer button), `remember` (note
//! the shown request) and `stale:<allow|deny>` (answer the noted one again),
//! `sleep:<ms>`, `wait:<frames>`, `until:<key>=<value>` (wait until the
//! state says so, for what the agent does on its own clock),
//! `expect:<key>=<value>` (the next state
//! line must say so), `dump` and `quit`. `\,` in a step is a comma. Before
//! it ends the check prints `REQUESTS failed=<misses>`.
//!
//! The steps press the card's real keys and buttons, so they answer for
//! real: they run only while the window is connected to the stand-in engine
//! ([`crate::engine::STAND_IN_ENGINE`]). Against any other engine, or with
//! no link, the check stops at the first step, says so and closes the
//! window; `navak-app` also refuses the flag unless `NAVAK_PIPE` names a
//! pipe of its own and the window starts no engine.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::questionnaire::QuestionnaireAnswer;
use gpui_kit::{App, Entity, Focusable as _, Keystroke, SharedString, Window};
use navak_core::request::RequestId;

use super::RequestsView;
use crate::composer_view::ComposerView;
use crate::requests::EntryState;
use crate::requests::answer::PermissionChoice;
use crate::requests::input::InputFetch;
use crate::requests::keys::{CardAction, Scope, action_for};
use crate::sidebar::Sidebar;

/// Keys a `key:` step may press.
pub const KEYS: [&str; 17] = [
    "enter", "escape", "f6", "f7", "tab", "y", "n", "s", "a", "m", "x", "1", "2", "3", "r",
    "shift-r", "d",
];

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestsStep {
    /// Open the session whose title holds this.
    Pick(String),
    /// Focus into the card (`true`) or the message field.
    Focus(bool),
    /// Type into the message field.
    Type(String),
    /// Press keys through the window (one of [`KEYS`]).
    Key(&'static str),
    /// The card's key, held.
    Held(String),
    /// What a button does.
    Click(CardAction),
    /// Write the refusal's reason.
    Reason(String),
    /// Choose option `o` of question `q`.
    Choose(usize, usize),
    /// The free answer of question `q`.
    Other(usize, String),
    /// Answer the questions.
    Submit,
    /// Note the shown request.
    Remember,
    /// Answer the noted request: allow (`true`) or deny.
    Stale(bool),
    /// Let real time pass.
    Sleep(u64),
    /// Let frames pass.
    Wait(u32),
    /// Wait until the state line holds `key=value`, at most
    /// [`UNTIL_LIMIT`]: things the agent does on its own clock.
    Until(String, String),
    /// The state line must hold `key=value`.
    Expect(String, String),
    /// Print the state.
    Dump,
    /// Close the window.
    Quit,
}

impl RequestsStep {
    /// Parses a chain; `None` names no step (the place is in the error of
    /// the caller).
    pub fn parse_chain(chain: &str) -> Option<Vec<Self>> {
        split_steps(chain)
            .iter()
            .map(|step| Self::parse(step))
            .collect()
    }

    fn parse(step: &str) -> Option<Self> {
        let (name, value) = match step.split_once(':') {
            Some((name, value)) => (name, Some(value)),
            None => (step, None),
        };
        let click = |what: &str| match what {
            "allow" => Some(CardAction::AllowOnce),
            "session" => Some(CardAction::AllowSession),
            "always" => Some(CardAction::AllowAlways),
            "deny" => Some(CardAction::Deny),
            "cancel" => Some(CardAction::Cancel),
            _ => None,
        };
        Some(match (name, value) {
            ("pick", Some(part)) if !part.is_empty() => Self::Pick(part.to_owned()),
            ("focus", Some("card")) => Self::Focus(true),
            ("focus", Some("field")) => Self::Focus(false),
            ("type", Some(text)) => Self::Type(text.to_owned()),
            ("key", Some(keys)) => Self::Key(KEYS.into_iter().find(|k| *k == keys)?),
            ("held", Some(keys)) => {
                action_for(keys, Scope::Card)?;
                Self::Held(keys.to_owned())
            }
            ("click", Some(what)) => Self::Click(click(what)?),
            ("reason", Some(text)) => Self::Reason(text.to_owned()),
            ("choose", Some(pair)) => {
                let (q, o) = pair.split_once(':')?;
                Self::Choose(q.parse().ok()?, o.parse().ok()?)
            }
            ("other", Some(pair)) => {
                let (q, text) = pair.split_once(':')?;
                Self::Other(q.parse().ok()?, text.to_owned())
            }
            ("submit", None) => Self::Submit,
            ("remember", None) => Self::Remember,
            ("stale", Some("allow")) => Self::Stale(true),
            ("stale", Some("deny")) => Self::Stale(false),
            ("sleep", Some(ms)) => Self::Sleep(ms.parse().ok()?),
            ("wait", Some(n)) => Self::Wait(n.parse().ok()?),
            ("until", Some(pair)) => {
                let (key, value) = pair.split_once('=')?;
                Self::Until(key.to_owned(), value.to_owned())
            }
            ("expect", Some(pair)) => {
                let (key, value) = pair.split_once('=')?;
                Self::Expect(key.to_owned(), value.to_owned())
            }
            ("dump", None) => Self::Dump,
            ("quit", None) => Self::Quit,
            _ => return None,
        })
    }

    /// The step without its text: the log carries counts only.
    fn name(&self) -> String {
        match self {
            Self::Type(text) => format!("type({})", text.chars().count()),
            Self::Reason(text) => format!("reason({})", text.chars().count()),
            Self::Other(q, text) => format!("other({q},{})", text.chars().count()),
            Self::Pick(_) => "pick".to_owned(),
            other => format!("{other:?}"),
        }
    }
}

/// Whether `step` may run with the link at `link`: only against the
/// stand-in engine. Every step counts, not only those that answer: a step
/// that only looks prepares the next, and a check that half ran against a
/// real engine has already gone wrong.
pub fn may_run(_step: &RequestsStep, link: &crate::engine::LinkState) -> bool {
    crate::engine::is_stand_in(link)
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

/// Frames between steps, so layouts and answers settle.
const SETTLE_FRAMES: u32 = 8;

/// The longest an `until:` step waits.
pub const UNTIL_LIMIT: Duration = Duration::from_secs(15);

struct State {
    steps: Vec<RequestsStep>,
    next: usize,
    wait: u32,
    until: Option<Instant>,
    started: bool,
    composer: Option<Entity<ComposerView>>,
    sidebar: Option<Entity<Sidebar>>,
    noted: Option<RequestId>,
    waiting_since: Option<Instant>,
    expects: Vec<(String, String)>,
    failed: u32,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct RequestsProbe(Rc<RefCell<State>>);

impl RequestsProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<RequestsStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            wait: SETTLE_FRAMES,
            until: None,
            started: false,
            composer: None,
            sidebar: None,
            noted: None,
            waiting_since: None,
            expects: Vec::new(),
            failed: 0,
        })))
    }

    /// The message field and the panel the steps act on.
    pub fn with_window(self, composer: Entity<ComposerView>, sidebar: Entity<Sidebar>) -> Self {
        {
            let mut state = self.0.borrow_mut();
            state.composer = Some(composer);
            state.sidebar = Some(sidebar);
        }
        self
    }

    /// Starts once; later calls do nothing.
    pub fn start(&self, view: Entity<RequestsView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(view, window);
    }

    fn schedule(&self, view: Entity<RequestsView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(view, window, cx));
    }

    fn tick(&self, view: Entity<RequestsView>, window: &mut Window, cx: &mut App) {
        view.update(cx, |_, cx| cx.notify());
        let step = {
            let mut state = self.0.borrow_mut();
            if state.until.is_some_and(|until| Instant::now() < until) {
                None
            } else if state.wait > 0 {
                state.until = None;
                state.wait -= 1;
                None
            } else {
                state.until = None;
                state.steps.get(state.next).cloned()
            }
        };
        let Some(step) = step else {
            let done = {
                let state = self.0.borrow();
                state.next >= state.steps.len() && state.wait == 0 && state.until.is_none()
            };
            if done {
                self.finish();
                return;
            }
            self.schedule(view, window);
            return;
        };
        let link = view.read(cx).link().clone();
        if !may_run(&step, &link) {
            println!("REQUESTS refused=not-the-stand-in-engine");
            self.0.borrow_mut().failed += 1;
            self.finish();
            cx.quit();
            return;
        }
        if let RequestsStep::Until(key, want) = &step {
            let line = self.report(&view, window, cx);
            let met = crate::composer_view::probe::field_of(&line, key) == Some(want.as_str());
            let mut state = self.0.borrow_mut();
            let since = *state.waiting_since.get_or_insert_with(Instant::now);
            if !met && since.elapsed() < UNTIL_LIMIT {
                drop(state);
                self.schedule(view, window);
                return;
            }
            state.waiting_since = None;
            if !met {
                state.failed += 1;
                println!("REQUESTS until_failed key={key} want={want}");
            }
        }
        self.run(&step, &view, window, cx);
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                RequestsStep::Wait(frames) => frames,
                // A met `until` goes on at once: the next step may have to
                // land inside a short window the awaited state opened (the
                // hold of a card whose content just changed).
                RequestsStep::Expect(..)
                | RequestsStep::Remember
                | RequestsStep::Sleep(_)
                | RequestsStep::Until(..) => 0,
                _ => SETTLE_FRAMES,
            };
            if let RequestsStep::Sleep(ms) = step {
                state.until = Some(Instant::now() + Duration::from_millis(ms));
            }
        }
        if !matches!(
            step,
            RequestsStep::Wait(_)
                | RequestsStep::Expect(..)
                | RequestsStep::Sleep(_)
                | RequestsStep::Remember
        ) {
            let line = self.report(&view, window, cx);
            println!("REQUESTS step={} {line}", step.name());
            self.check(&line);
        }
        if step == RequestsStep::Quit {
            self.finish();
            cx.quit();
            return;
        }
        self.schedule(view, window);
    }

    fn run(
        &self,
        step: &RequestsStep,
        view: &Entity<RequestsView>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (composer, sidebar) = {
            let state = self.0.borrow();
            (state.composer.clone(), state.sidebar.clone())
        };
        match step {
            RequestsStep::Pick(part) => {
                let picked = sidebar
                    .is_some_and(|sidebar| sidebar.update(cx, |s, cx| s.pick(part, window, cx)));
                if !picked {
                    println!("REQUESTS note=\"no session to pick\"");
                }
            }
            RequestsStep::Focus(true) => {
                if !view.update(cx, |view, cx| view.take_focus(window, cx)) {
                    println!("REQUESTS note=\"no card to focus\"");
                }
            }
            RequestsStep::Focus(false) => {
                if let Some(composer) = composer {
                    composer.update(cx, |field, cx| field.take_focus(window, cx));
                }
            }
            RequestsStep::Type(text) => {
                if let Some(composer) = composer {
                    composer.update(cx, |field, cx| field.type_text(text, window, cx));
                }
            }
            RequestsStep::Key(keys) => match Keystroke::parse(keys) {
                Ok(keystroke) => {
                    window.dispatch_keystroke(keystroke, cx);
                }
                Err(error) => println!("REQUESTS note=\"bad keys: {error}\""),
            },
            RequestsStep::Held(keys) => {
                if let Some(action) = action_for(keys, Scope::Card) {
                    view.update(cx, |view, cx| view.run(action, true, window, cx));
                }
            }
            RequestsStep::Click(action) => {
                view.update(cx, |view, cx| view.run(*action, false, window, cx));
            }
            RequestsStep::Reason(text) => {
                let reason = view.read(cx).reason().clone();
                let text = text.clone();
                reason.update(cx, |input, cx| input.set_value(text, window, cx));
            }
            RequestsStep::Choose(q, o) => {
                if let Some(state) = view.read(cx).questionnaire().cloned() {
                    let item = format!("q{q}");
                    let value: SharedString = format!("o{o}").into();
                    state.update(cx, |state, cx| {
                        let mut choices: Vec<SharedString> = state
                            .answer(&item)
                            .map(|answer| answer.choices().to_vec())
                            .unwrap_or_default();
                        let multiple = state.item_state(&item).is_some_and(|i| i.is_multiple());
                        if !multiple {
                            choices.clear();
                        }
                        choices.push(value);
                        let answer = QuestionnaireAnswer::new().with_choices(choices);
                        if let Err(error) = state.set_answer(&item, answer, window, cx) {
                            println!("REQUESTS note=\"cannot choose: {error}\"");
                        }
                    });
                }
            }
            RequestsStep::Other(q, text) => {
                if let Some(state) = view.read(cx).questionnaire().cloned() {
                    let item = format!("q{q}");
                    let text = text.clone();
                    state.update(cx, |state, cx| {
                        if let Err(error) = state.set_input_value(&item, text, window, cx) {
                            println!("REQUESTS note=\"cannot write: {error}\"");
                        }
                    });
                }
            }
            RequestsStep::Submit => {
                view.update(cx, |view, cx| view.submit_question(window, cx));
            }
            RequestsStep::Remember => {
                let shown = view.read(cx).shown.clone();
                self.0.borrow_mut().noted = shown;
            }
            RequestsStep::Stale(allow) => {
                let noted = self.0.borrow().noted.clone();
                if let Some(id) = noted {
                    let choice = if *allow {
                        PermissionChoice::AllowOnce
                    } else {
                        PermissionChoice::Deny(String::new())
                    };
                    view.update(cx, |view, cx| view.answer_noted(&id, &choice, window, cx));
                }
            }
            RequestsStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            RequestsStep::Sleep(_)
            | RequestsStep::Wait(_)
            | RequestsStep::Until(..)
            | RequestsStep::Dump
            | RequestsStep::Quit => {}
        }
    }

    fn report(&self, view: &Entity<RequestsView>, window: &Window, cx: &mut App) -> String {
        let composer = self.0.borrow().composer.clone();
        let in_field = composer.is_some_and(|c| c.read(cx).has_focus(window, cx));
        let view = view.read(cx);
        let in_reason = view.reason.read(cx).focus_handle(cx).is_focused(window);
        let focus = if in_reason {
            "reason"
        } else if view.has_focus(window, cx) {
            "card"
        } else if in_field {
            "field"
        } else {
            "other"
        };
        let session = view.session.as_ref();
        let entry = session.and_then(|session| view.model.current(session));
        let shown = entry.map_or("-", |entry| entry.request.id.as_str());
        let kind = entry.map_or_else(|| "-".to_owned(), |e| format!("{:?}", e.request.kind));
        let state = entry.map_or("-", |entry| match entry.state {
            EntryState::Open => "open",
            EntryState::Answering(_) => "answering",
            EntryState::Unsure => "unsure",
        });
        let position = session
            .and_then(|session| view.model.position(session))
            .map_or_else(|| "-".to_owned(), |(n, total)| format!("{n}/{total}"));
        let notice = session
            .and_then(|session| view.model.notice(session))
            .map_or_else(
                || "-".to_owned(),
                |notice| format!("{notice:?}").replace(' ', ""),
            );
        let input = match view.input_state() {
            None => "whole".to_owned(),
            Some(None) => "asked".to_owned(),
            Some(Some(InputFetch::Loading(_))) => "loading".to_owned(),
            Some(Some(InputFetch::Loaded)) => "loaded".to_owned(),
            Some(Some(InputFetch::Failed(failure))) => format!("failed:{failure:?}"),
        };
        let allow = entry.is_some_and(|entry| {
            entry.request.kind != navak_core::request::RequestKind::Question
                && view.blocked().is_none()
        });
        let lines = view
            .lines
            .as_ref()
            .filter(|(id, _)| Some(id) == entry.map(|e| &e.request.id))
            .map_or(0, |(_, lines)| lines.text_lines);
        let confirm = view
            .confirming()
            .map_or_else(|| "-".to_owned(), |action| format!("{action:?}"));
        format!(
            "shown={shown} kind={kind} state={state} position={position} notice={notice} total={} waiting={} focus={focus} armed={} answered={} turned_away={} questions={} input={input} allow={allow} lines={lines} confirm={confirm}",
            view.model.total(),
            view.model.waiting_sessions().len(),
            view.armed(),
            view.answered,
            view.turned_away,
            view.question
                .as_ref()
                .map_or(0, |card| card.questions.len()),
        )
    }

    fn check(&self, line: &str) {
        let mut state = self.0.borrow_mut();
        for (key, want) in std::mem::take(&mut state.expects) {
            let got = crate::composer_view::probe::field_of(line, &key).unwrap_or("<none>");
            if got != want {
                state.failed += 1;
                println!("REQUESTS expect_failed key={key} want={want} got={got}");
            }
        }
    }

    fn finish(&self) {
        let mut state = self.0.borrow_mut();
        let unchecked = std::mem::take(&mut state.expects).len() as u32;
        state.failed += unchecked;
        println!("REQUESTS failed={}", state.failed);
        println!("REQUESTS done");
    }
}

impl RequestsView {
    /// Answers `request` as if its card were still on screen: the way a
    /// press that comes late reaches the view. Only the shown request can
    /// be answered, so this one is refused once it is not.
    pub fn answer_noted(
        &mut self,
        request: &RequestId,
        choice: &PermissionChoice,
        window: &mut Window,
        cx: &mut gpui_kit::Context<Self>,
    ) -> bool {
        let shown = self.shown_request().map(|r| r.id.clone());
        let blocked = self.blocked();
        let Some(answer) = self
            .shown_request()
            .filter(|_| shown.as_ref() == Some(request))
            .and_then(|r| crate::requests::answer::permission_answer(r, choice, blocked))
        else {
            // Not the request on screen: nothing goes out. Sending it to the
            // engine would only be refused, and it must never reach another.
            self.turned_away += 1;
            return false;
        };
        self.send(request, answer, None, false, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_parses_and_bad_steps_do_not() {
        assert_eq!(
            RequestsStep::parse_chain(
                "pick:Запросы,focus:card,key:enter,held:enter,click:session,reason:Не здесь\\, ладно,choose:1:0,other:0:своё,submit,remember,stale:allow,sleep:500,wait:3,until:shown=-,expect:shown=perm-bash,dump,quit"
            ),
            Some(vec![
                RequestsStep::Pick("Запросы".to_owned()),
                RequestsStep::Focus(true),
                RequestsStep::Key("enter"),
                RequestsStep::Held("enter".to_owned()),
                RequestsStep::Click(CardAction::AllowSession),
                RequestsStep::Reason("Не здесь, ладно".to_owned()),
                RequestsStep::Choose(1, 0),
                RequestsStep::Other(0, "своё".to_owned()),
                RequestsStep::Submit,
                RequestsStep::Remember,
                RequestsStep::Stale(true),
                RequestsStep::Sleep(500),
                RequestsStep::Wait(3),
                RequestsStep::Until("shown".to_owned(), "-".to_owned()),
                RequestsStep::Expect("shown".to_owned(), "perm-bash".to_owned()),
                RequestsStep::Dump,
                RequestsStep::Quit,
            ])
        );
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
        for bad in [
            "fly",
            "key:ctrl-q",
            "held:q",
            "click:maybe",
            "choose:1",
            "stale:",
            "focus:panel",
        ] {
            assert_eq!(RequestsStep::parse_chain(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_check_never_acts_against_a_real_engine() {
        use crate::engine::{LinkState, STAND_IN_ENGINE, UnavailableReason};
        let steps = RequestsStep::parse_chain(
            "focus:card,key:enter,key:y,held:enter,click:allow,click:always,click:deny,submit,stale:allow,dump,quit",
        )
        .unwrap_or_default();
        assert!(!steps.is_empty());
        let stand_in = LinkState::Connected {
            engine_version: STAND_IN_ENGINE.to_owned(),
        };
        for link in [
            LinkState::Connected {
                engine_version: "0.4.0".to_owned(),
            },
            LinkState::Connected {
                engine_version: String::new(),
            },
            LinkState::Connecting,
            LinkState::Reconnecting,
            LinkState::Unavailable(UnavailableReason::ConnectionLost),
        ] {
            for step in &steps {
                assert!(
                    !may_run(step, &link),
                    "{step:?} ran with the link at {link:?}"
                );
            }
        }
        for step in &steps {
            assert!(may_run(step, &stand_in), "{step:?} against the stand-in");
        }
    }

    #[test]
    fn the_log_carries_no_typed_text() {
        let step = RequestsStep::Reason("секрет".to_owned());
        assert!(!step.name().contains("секрет"));
        let step = RequestsStep::Other(0, "секрет".to_owned());
        assert!(!step.name().contains("секрет"));
    }
}
