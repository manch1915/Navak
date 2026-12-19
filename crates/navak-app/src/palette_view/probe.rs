//! A check of the palette, the keys screen and the window's focus ring
//! without live input (`navak-app --palette-act=…`).
//!
//! Once the session list is in, the steps run one after another and a
//! `PALETTE` line after each says what the window shows: whether the
//! palette and the keys screen are open, where focus is, how many entries
//! are listed, the timings, the grouping, the selected session and whether
//! it is pinned, and the last choice run. Typed text is never printed, only
//! its length.
//!
//! Steps: `key:<keys>` (a real keystroke through the key map, one of
//! [`KEYS`]), `focus:panel|feed|field` (put focus there as `F6` would),
//! `type:<text>` (the palette's query), `pick:<action name>` (choose that
//! command in the open palette, as `Enter` on it would; `pick:agent:codex`
//! chooses an agent of a new session, `pick:folder` its first folder),
//! `session:<title part>` (choose that session), `history:<text>` (the
//! history search's query, as if typed), `expect:<key>=<value>`
//! (checked at once,
//! after the step before it settled),
//! `until:<key>=<value>` (at most [`UNTIL_FRAMES`] frames), `wait:<frames>`,
//! `dump` and `quit`. A miss prints `PALETTE expect_failed`; at the end the
//! check prints `PALETTE failed=<misses>` and `PALETTE done`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use gpui_kit::{App, Entity, Keystroke, Window};

use crate::commands::model::Choice;
use crate::switches_view::probe::field_of;
use crate::window::{MainWindow, Region};

/// Keys a `key:` step may press.
pub const KEYS: [&str; 35] = [
    "ctrl-k",
    "ctrl-n",
    "ctrl-shift-p",
    "ctrl-shift-s",
    "ctrl-/",
    "escape",
    "enter",
    "up",
    "down",
    "left",
    "right",
    "space",
    "f6",
    "shift-f6",
    "ctrl-alt-b",
    "ctrl-alt-g",
    "ctrl-alt-p",
    "f7",
    "tab",
    "ctrl-alt-l",
    "ctrl-shift-f",
    "ctrl-shift-j",
    "ctrl-t",
    "alt-a",
    "alt-d",
    "n",
    "e",
    "i",
    "pagedown",
    "shift-down",
    "ctrl-shift-o",
    "ctrl-alt-v",
    "ctrl-alt-k",
    "ctrl-alt-n",
    "ctrl-alt-i",
];

/// The most frames an `until:` step waits.
pub const UNTIL_FRAMES: u32 = 600;

const SETTLE_FRAMES: u32 = 6;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteStep {
    /// Press keys (one of [`KEYS`]).
    Key(&'static str),
    /// Traverse the ordinary tab order until a browser control has keyboard focus.
    TabTo(String),
    /// Put focus into a region.
    Focus(Region),
    /// Type the palette's query.
    Type(String),
    /// Choose the command with this action name.
    Pick(String),
    /// Choose the first session whose title holds this text.
    Session(String),
    /// Type the history search's query.
    History(String),
    /// Fill the focused project address editor in the offscreen scenario.
    Address(String),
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

/// A chain with a step that is not one; names its place only, never the
/// text of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("step {0} is not a known step")]
pub struct ChainError(pub usize);

impl PaletteStep {
    /// Parses `focus:field,key:ctrl-k,type:груп,pick:sidebar::ToggleGrouping`;
    /// the error names the first bad step, counted from 1.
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
            ("focus", Some("panel")) => Self::Focus(Region::Panel),
            ("focus", Some("feed")) => Self::Focus(Region::Feed),
            ("focus", Some("field")) => Self::Focus(Region::Field),
            ("type", Some(text)) => Self::Type(text.to_owned()),
            ("pick", Some(id)) if !id.is_empty() => Self::Pick(id.to_owned()),
            ("session", Some(text)) if !text.is_empty() => Self::Session(text.to_owned()),
            ("history", Some(text)) => Self::History(text.to_owned()),
            ("address", Some(text)) if text.len() <= navak_ipc::PREVIEW_ADDRESS_BYTES => {
                Self::Address(text.to_owned())
            }
            ("expect", Some(p)) => {
                let (key, value) = pair(p)?;
                Self::Expect(key, value)
            }
            (
                "tab-to",
                Some(
                    control @ ("start"
                    | "review"
                    | "restart"
                    | "page"
                    | "reload"
                    | "responsive"
                    | "phone"
                    | "tablet"
                    | "address"
                    | "go"
                    | "back"
                    | "forward"
                    | "new-tab"
                    | "pick"
                    | "close-tab"
                    | "tab-1"
                    | "tab-2"
                    | "launch-details"
                    | "preview-record-start"
                    | "preview-record-add"
                    | "preview-record-save"
                    | "preview-record-cancel"),
                ),
            ) => Self::TabTo(control.to_owned()),
            ("until", Some(p)) => {
                let (key, value) = pair(p)?;
                Self::Until(key, value)
            }
            ("wait", Some(n)) => Self::Wait(n.parse().ok()?),
            _ => return None,
        })
    }

    /// The step for the output: typed text as its length only.
    fn name(&self) -> String {
        match self {
            Self::Type(text) => format!("type({})", text.chars().count()),
            Self::Session(text) => format!("session({})", text.chars().count()),
            Self::History(text) => format!("history({})", text.chars().count()),
            Self::Address(text) => format!("address({})", text.chars().count()),
            other => format!("{other:?}").replace(' ', ""),
        }
    }
}

struct State {
    steps: Vec<PaletteStep>,
    next: usize,
    wait: u32,
    started: bool,
    until: Option<(String, String, u32)>,
    last_preview_stage: Option<(Option<u64>, &'static str)>,
    expects: Vec<(String, String)>,
    failed: u32,
    tab_steps: u8,
    fixture_css: Option<Receiver<&'static str>>,
}

/// The installed test writes these two receipts after observing the page's CSS requests.
fn fixture_css(steps: &[PaletteStep]) -> Option<Receiver<&'static str>> {
    let requested = steps.iter().any(|step| match step {
        PaletteStep::Until(key, value) => {
            key == "fixture_css" && matches!(value.as_str(), "phone" | "tablet")
        }
        _ => false,
    });
    if !requested || std::env::var("NAVAK_TEST_OFFSCREEN").as_deref() != Ok("1") {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("preview-fixture-css".into())
        .spawn(move || read_fixture_css(std::io::stdin().lock(), tx))
        .ok()?;
    Some(rx)
}

fn read_fixture_css(mut input: impl std::io::Read, tx: mpsc::Sender<&'static str>) {
    for (expected, preset) in [(b'P', "phone"), (b'T', "tablet")] {
        let mut byte = [0];
        if input.read_exact(&mut byte).is_err() || byte[0] != expected || tx.send(preset).is_err() {
            break;
        }
    }
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct PaletteProbe(Rc<RefCell<State>>);

impl PaletteProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<PaletteStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            fixture_css: fixture_css(&steps),
            steps,
            next: 0,
            wait: SETTLE_FRAMES * 4,
            started: false,
            until: None,
            last_preview_stage: None,
            expects: Vec::new(),
            failed: 0,
            tab_steps: 0,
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
        self.schedule(main, window);
    }

    fn schedule(&self, main: Entity<MainWindow>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(main, window, cx));
    }

    fn tick(&self, main: Entity<MainWindow>, window: &mut Window, cx: &mut App) {
        main.update(cx, |_, cx| cx.notify());
        let until = self.0.borrow_mut().until.take();
        if let Some((key, want, frames)) = until {
            let line = report(&main, window, cx);
            if key == "preview_visible" && want == "true" {
                let sample = main
                    .read(cx)
                    .side_panel()
                    .read(cx)
                    .preview_stage_for_probe();
                let mut state = self.0.borrow_mut();
                if let Some(event) =
                    preview_transition(&mut state.last_preview_stage, frames, sample)
                {
                    println!("{event}");
                }
            }
            let css = key == "fixture_css" && matches!(want.as_str(), "phone" | "tablet");
            let got = if css {
                self.0
                    .borrow()
                    .fixture_css
                    .as_ref()
                    .map_or("disabled", |events| match events.try_recv() {
                        Ok(preset) => preset,
                        Err(TryRecvError::Empty) => "waiting",
                        Err(TryRecvError::Disconnected) => "closed",
                    })
            } else {
                field_of(&line, &key).unwrap_or("<none>")
            };
            if got == want {
                println!("PALETTE step=until({key}={want}) frames={frames} {line}");
                self.check(&line);
            } else if frames >= UNTIL_FRAMES || (css && got != "waiting") {
                println!("PALETTE expect_failed until {key} want={want} got={got} {line}");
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
            self.schedule(main, window);
            return;
        };
        let missed = match &step {
            PaletteStep::TabTo(control) => {
                let line = report(&main, window, cx);
                let focused = field_of(&line, "runtime_control") == Some(control.as_str());
                if !focused
                    && self.0.borrow().tab_steps < 32
                    && let Ok(tab) = Keystroke::parse("tab")
                {
                    self.0.borrow_mut().tab_steps += 1;
                    window.dispatch_keystroke(tab, cx);
                    self.schedule(main, window);
                    return;
                }
                self.0.borrow_mut().tab_steps = 0;
                !focused
            }
            PaletteStep::Key(keys) => {
                match Keystroke::parse(keys) {
                    Ok(keystroke) => {
                        let release = matches!(*keys, "enter" | "space")
                            && window.context_stack().iter().any(|context| {
                                context.contains("SidePanelTabs")
                                    || context.contains("BrowserRuntimeControl")
                            });
                        window.dispatch_keystroke(keystroke.clone(), cx);
                        // dispatch_keystroke sends only KeyDown. Native controls
                        // finish keyboard activation on KeyUp.
                        if release {
                            window.dispatch_event(
                                gpui_kit::PlatformInput::KeyUp(gpui_kit::KeyUpEvent { keystroke }),
                                cx,
                            );
                        }
                    }
                    Err(error) => println!("PALETTE note=\"bad keys {keys}: {error}\""),
                }
                false
            }
            PaletteStep::Focus(region) => {
                main.update(cx, |this, cx| {
                    this.focus_region_for_check(*region, window, cx)
                });
                false
            }
            PaletteStep::Type(text) => {
                let palette = main.read(cx).palette().clone();
                palette.update(cx, |palette, cx| palette.set_query(text, window, cx));
                false
            }
            PaletteStep::Address(value) => {
                let panel = main.read(cx).side_panel().clone();
                !panel.update(cx, |panel, cx| {
                    panel.set_project_address_for_check(value, window, cx)
                })
            }
            PaletteStep::History(text) => {
                let search = main.read(cx).history_search.clone();
                search.update(cx, |search, cx| search.type_for_check(text, window, cx));
                false
            }
            PaletteStep::Pick(id) => {
                let palette = main.read(cx).palette().clone();
                !palette.update(cx, |palette, cx| {
                    pick(palette, |choice| picks(choice, id), window, cx)
                })
            }
            PaletteStep::Session(text) => {
                let palette = main.read(cx).palette().clone();
                !palette.update(cx, |palette, cx| {
                    let ids: Vec<String> = palette
                        .corpus()
                        .entries
                        .iter()
                        .filter(|entry| entry.title.contains(text.as_str()))
                        .filter_map(|entry| match &entry.choice {
                            Choice::Session(id) => Some(id.clone()),
                            _ => None,
                        })
                        .collect();
                    pick(
                        palette,
                        |choice| matches!(choice, Choice::Session(id) if ids.first() == Some(id)),
                        window,
                        cx,
                    )
                })
            }
            PaletteStep::Expect(key, value) => {
                // Checked now, after the previous step settled.
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
                let line = report(&main, window, cx);
                self.check(&line);
                false
            }
            PaletteStep::Until(key, value) => {
                self.0.borrow_mut().until = Some((key.clone(), value.clone(), 0));
                false
            }
            PaletteStep::Wait(_) | PaletteStep::Dump | PaletteStep::Quit => false,
        };
        if missed {
            println!(
                "PALETTE expect_failed step={} not_listed {}",
                step.name(),
                report(&main, window, cx)
            );
            self.0.borrow_mut().failed += 1;
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                PaletteStep::Wait(frames) => frames,
                PaletteStep::Expect(..) | PaletteStep::Until(..) => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(
            step,
            PaletteStep::Wait(_) | PaletteStep::Expect(..) | PaletteStep::Until(..)
        ) {
            let line = report(&main, window, cx);
            println!("PALETTE step={} {line}", step.name());
            self.check(&line);
        }
        if step == PaletteStep::Quit {
            self.finish();
            cx.quit();
            return;
        }
        self.schedule(main, window);
    }

    fn check(&self, line: &str) {
        let mut state = self.0.borrow_mut();
        for (key, want) in std::mem::take(&mut state.expects) {
            let got = field_of(line, &key).unwrap_or("<none>");
            if got != want {
                state.failed += 1;
                println!("PALETTE expect_failed key={key} want={want} got={got}");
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
        println!("PALETTE failed={}", state.failed);
        println!("PALETTE done");
    }
}

fn preview_transition(
    previous: &mut Option<(Option<u64>, &'static str)>,
    frame: u32,
    sample: (Option<u64>, &'static str),
) -> Option<String> {
    let same = previous.replace(sample) == Some(sample);
    if same && frame != 0 {
        return None;
    }
    let (id, stage) = sample;
    let id = id.map_or_else(|| "-".to_owned(), |id| id.to_string());
    Some(format!(
        "PREVIEW_TRANSITION frame={frame} view_id={id} preview_stage={stage}"
    ))
}

/// Whether a `pick:` step names `choice`: a command by its action name,
/// `agent:<claude|codex>` an agent of a new session, `folder` any of its
/// folders.
fn picks(choice: &Choice, id: &str) -> bool {
    match choice {
        Choice::Plugin { .. } => choice.usage_key() == id,
        Choice::Command(c) => *c == id,
        Choice::Agent(agent) => id
            .strip_prefix("agent:")
            .is_some_and(|name| name.eq_ignore_ascii_case(&format!("{agent:?}"))),
        Choice::Folder(_) => id == "folder",
        Choice::WorktreeFolder(_) => id == "worktree",
        Choice::Provider(index) => id
            .strip_prefix("provider:")
            .is_some_and(|wanted| wanted == index.to_string()),
        Choice::AcpCommand => id == "acp",
        Choice::AcpAdd => id == "acp-add",
        Choice::Session(_) => false,
    }
}

/// Chooses the first ranked entry `wanted` says yes to, as `Enter` on its
/// row would; `false` when none is shown.
pub(crate) fn pick(
    palette: &mut super::PaletteView,
    wanted: impl Fn(&Choice) -> bool,
    window: &mut Window,
    cx: &mut gpui_kit::Context<super::PaletteView>,
) -> bool {
    let place = palette
        .ranked()
        .sections
        .iter()
        .enumerate()
        .find_map(|(section, list)| {
            list.hits.iter().enumerate().find_map(|(row, hit)| {
                let entry = palette.corpus().entries.get(hit.entry)?;
                wanted(&entry.choice).then_some((section, row))
            })
        });
    match place {
        Some((section, row)) => {
            palette.confirm(section, row, window, cx);
            true
        }
        None => false,
    }
}

/// The state in one line: no session titles, no typed text.
pub fn report(main: &Entity<MainWindow>, window: &Window, cx: &App) -> String {
    let this = main.read(cx);
    let palette = this.palette().read(cx);
    let sidebar = this.sidebar().read(cx);
    let selected = sidebar.selected_summary();
    let (last, runs) = palette.last_run();
    let last = match last {
        Some(Choice::Plugin { id, command, .. }) => {
            let masker =
                crate::secrets::Redaction::installed_masker(cx, palette.strings.secrets.lang);
            format!(
                "plugin:{}:{}",
                masker.mask_owned(id.clone()),
                masker.mask_owned(command.clone())
            )
        }
        Some(Choice::Command(id)) => (*id).to_owned(),
        Some(Choice::Session(id)) => format!("session:{id}"),
        Some(Choice::Agent(agent)) => format!("agent:{agent:?}"),
        // A folder's path is private: the kind only.
        Some(Choice::Folder(_)) => "folder".to_owned(),
        Some(Choice::WorktreeFolder(_)) => "worktree".to_owned(),
        Some(Choice::Provider(index)) => format!("provider:{index}"),
        Some(Choice::AcpCommand) => "acp".to_owned(),
        Some(Choice::AcpAdd) => "acp-add".to_owned(),
        None => "-".to_owned(),
    };
    let new_session = match this.new_session().step() {
        crate::new_session::Step::Closed => "closed".to_owned(),
        crate::new_session::Step::Agent => "agent".to_owned(),
        crate::new_session::Step::AddAgent => "add-agent".to_owned(),
        crate::new_session::Step::Folder(agent) => format!("folder:{agent:?}"),
        crate::new_session::Step::Provider(agent) => format!("provider:{agent:?}"),
        crate::new_session::Step::Creating { agent, .. } => format!("creating:{agent:?}"),
        crate::new_session::Step::Verifying { agent, .. } => format!("verifying:{agent:?}"),
    };
    let agents: Vec<String> = this
        .new_session()
        .agents()
        .iter()
        .map(|row| format!("{:?}:{:?}", row.agent, row.availability).replace(['(', ')'], ""))
        .collect();
    let stats = palette.stats();
    let extensions_finished = palette.extensions.confirmed;
    let activated = palette.extensions.activated;
    let rechecked = palette.extensions.listings > 1;
    let unconfirmed = palette.extensions.unconfirmed;
    let extensions = palette
        .corpus()
        .entries
        .iter()
        .filter(|e| matches!(e.choice, Choice::Plugin { .. }))
        .count();
    let field = this.composer().read(cx);
    let voice = field.dictation_state();
    let draft = field.input().read(cx);
    let draft_bytes = draft.text().len();
    let draft_tokens = draft.tokens().len();
    let sent = field.sent_count();

    let panel = crate::side_panel::probe::browser_report(this.side_panel(), window, cx);
    format!(
        "palette={} keys={} focus={} hits={} extensions={extensions} extensions_finished={extensions_finished} activated={activated} rechecked={rechecked} unconfirmed={unconfirmed} ranks={} handler_max_us={} rank_us={} query_len={} \
         {panel} voice={voice} draft_bytes={draft_bytes} draft_tokens={draft_tokens} sent={sent} grouping={:?} selected={} pinned={} side={} runs={runs} last={last} picker={}          new_session={new_session} agents={} agent={}",
        if palette.is_open() { "open" } else { "closed" },
        if palette.keys_open() {
            "open"
        } else {
            "closed"
        },
        this.focus_name(window, cx),
        palette.ranked().len(),
        stats.ranks,
        stats.handler_max_us,
        stats.rank_us,
        palette.query(cx).chars().count(),
        sidebar.grouping(),
        selected.map_or("-", |summary| summary.id.as_str()),
        selected.is_some_and(|summary| summary.pinned),
        if this.side_panel().read(cx).host().shown().is_some() {
            "open"
        } else {
            "closed"
        },
        palette.picker().unwrap_or("-"),
        if agents.is_empty() {
            "-".to_owned()
        } else {
            agents.join("/")
        },
        selected.map_or_else(|| "-".to_owned(), |summary| format!("{:?}", summary.agent)),
    )
    .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_wait_prints_only_stage_or_view_changes_and_the_first_frame() {
        let mut previous = None;
        let opening = (Some(7), "opening");
        let failed = (Some(7), "open_failed");
        assert_eq!(
            preview_transition(&mut previous, 0, opening).as_deref(),
            Some("PREVIEW_TRANSITION frame=0 view_id=7 preview_stage=opening")
        );
        assert_eq!(preview_transition(&mut previous, 1, opening), None);
        assert_eq!(
            preview_transition(&mut previous, 2, failed).as_deref(),
            Some("PREVIEW_TRANSITION frame=2 view_id=7 preview_stage=open_failed")
        );
        assert_eq!(
            preview_transition(&mut previous, UNTIL_FRAMES, failed),
            None
        );
        assert!(preview_transition(&mut previous, 0, failed).is_some());
        assert!(preview_transition(&mut previous, 1, (Some(8), "open_failed")).is_some());
    }

    #[test]
    fn css_receipts_require_the_expected_bytes_even_if_the_pipe_closes() {
        for (bytes, expected) in [
            (&b"PT"[..], &["phone", "tablet"][..]),
            (&b"P"[..], &["phone"][..]),
            (&b"PP"[..], &["phone"][..]),
            (&b"T"[..], &[][..]),
            (&b""[..], &[][..]),
        ] {
            let (tx, rx) = mpsc::channel();
            read_fixture_css(bytes, tx);
            assert_eq!(rx.into_iter().collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn a_chain_parses_and_names_no_typed_text() {
        let steps = PaletteStep::parse_chain(
            "focus:field,key:ctrl-k,type:груп,pick:sidebar::ToggleGrouping,session:Ревью,until:palette=closed,wait:3,quit",
        );
        assert_eq!(
            steps,
            Ok(vec![
                PaletteStep::Focus(Region::Field),
                PaletteStep::Key("ctrl-k"),
                PaletteStep::Type("груп".to_owned()),
                PaletteStep::Pick("sidebar::ToggleGrouping".to_owned()),
                PaletteStep::Session("Ревью".to_owned()),
                PaletteStep::Until("palette".to_owned(), "closed".to_owned()),
                PaletteStep::Wait(3),
                PaletteStep::Quit,
            ])
        );
        assert_eq!(
            PaletteStep::parse_chain("tab-to:pick,key:ctrl-shift-s,until:draft_tokens=1"),
            Ok(vec![
                PaletteStep::TabTo("pick".into()),
                PaletteStep::Key("ctrl-shift-s"),
                PaletteStep::Until("draft_tokens".into(), "1".into()),
            ])
        );
        assert_eq!(PaletteStep::parse_chain("key:ctrl-x"), Err(ChainError(1)));
        assert_eq!(
            PaletteStep::parse_chain("dump,focus:nowhere"),
            Err(ChainError(2))
        );
        assert_eq!(PaletteStep::Type("секрет".to_owned()).name(), "type(6)");
        assert_eq!(
            PaletteStep::parse_chain("pick:agent:codex,pick:folder"),
            Ok(vec![
                PaletteStep::Pick("agent:codex".to_owned()),
                PaletteStep::Pick("folder".to_owned()),
            ])
        );
        use navak_core::model::AgentKind;
        assert!(picks(&Choice::Agent(AgentKind::Codex), "agent:codex"));
        assert!(!picks(&Choice::Agent(AgentKind::Claude), "agent:codex"));
        assert!(picks(&Choice::Folder("C:/w".to_owned()), "folder"));
        assert!(picks(
            &Choice::Command("palette::ShowKeys"),
            "palette::ShowKeys"
        ));
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }
}
