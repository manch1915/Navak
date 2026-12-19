//! A check of the right-hand panel without live input (`navak-app
//! --panel-act=…`).
//!
//! Once the MCP list was read on the first connection, the steps run one
//! after another and a `PANEL` line after each says what the panel shows:
//! the tab, focus, the servers and the highlighted one with its action, the
//! journal, the profiles, and for the resources the snapshots asked for so
//! far, the groups, the highlight, the confirmation and the last action.
//!
//! Steps: `key:<keys>` (a real keystroke through the window's keymap, one of
//! [`KEYS`]), `server:<name>` (highlight that server), `session` (highlight
//! the first session of the resources), `expect:<key>=<value>`,
//! `until:<key>=<value>` (at most [`UNTIL_FRAMES`] frames), `wait:<frames>`,
//! `dump` and `quit`. A miss prints `PANEL expect_failed`; before it ends
//! the check prints `PANEL failed=<misses>` and `PANEL done`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Entity, Keystroke, Window};

use super::Tab;
use super::view::SidePanelView;
use crate::mcp_panel::import::ClaudeImport;
use crate::mcp_panel::{ListState, Outcome, ServerAction};
use crate::resources::{ActOutcome, Freshness, Group, SessionAct};
use crate::switches_view::probe::field_of;

/// Keys a `key:` step may press.
pub const KEYS: [&str; 19] = [
    "ctrl-alt-b",
    "ctrl-alt-m",
    "ctrl-alt-u",
    "up",
    "down",
    "left",
    "right",
    "enter",
    "space",
    "r",
    "s",
    "l",
    "i",
    "c",
    "z",
    "delete",
    "o",
    "escape",
    "tab",
];

/// The most frames an `until:` step waits; restarts on the stand-in engine
/// take seconds.
pub const UNTIL_FRAMES: u32 = 1_500;

const SETTLE_FRAMES: u32 = 6;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelStep {
    /// Press keys (one of [`KEYS`]).
    Key(&'static str),
    /// Highlight the server of this name.
    Server(String),
    /// Highlight the first session among the resources.
    Session,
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

impl PanelStep {
    /// Parses `key:ctrl-alt-m,until:mcp=ready,server:github,key:r`; the
    /// error names the first bad step, counted from 1.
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
            ("session", None) => Self::Session,
            ("server", Some(name)) => Self::Server(name.to_owned()),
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

struct State {
    steps: Vec<PanelStep>,
    next: usize,
    wait: u32,
    started: bool,
    until: Option<(String, String, u32)>,
    expects: Vec<(String, String)>,
    failed: u32,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct PanelProbe(Rc<RefCell<State>>);

impl PanelProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<PanelStep>) -> Self {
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
    pub fn start(&self, view: Entity<SidePanelView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(view, window);
    }

    fn schedule(&self, view: Entity<SidePanelView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(view, window, cx));
    }

    fn tick(&self, view: Entity<SidePanelView>, window: &mut Window, cx: &mut App) {
        view.update(cx, |_, cx| cx.notify());
        let until = self.0.borrow_mut().until.take();
        if let Some((key, want, frames)) = until {
            let line = report(&view, window, cx);
            let got = field_of(&line, &key).unwrap_or("<none>").to_owned();
            if got == want {
                println!("PANEL step=until({key}={want}) frames={frames} {line}");
                self.check(&line);
            } else if frames >= UNTIL_FRAMES {
                println!("PANEL expect_failed until {key} want={want} got={got} {line}");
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
            PanelStep::Key(keys) => match Keystroke::parse(keys) {
                Ok(keystroke) => {
                    window.dispatch_keystroke(keystroke, cx);
                }
                Err(error) => println!("PANEL note=\"bad keys {keys}: {error}\""),
            },
            PanelStep::Server(name) => {
                let found = view.update(cx, |this, cx| {
                    let server = this
                        .mcp
                        .servers()
                        .iter()
                        .find(|row| row.status.name.as_str() == name)
                        .map(|row| row.status.name.clone());
                    if let Some(server) = &server {
                        this.select_server(server, cx);
                    }
                    server.is_some()
                });
                if !found {
                    println!("PANEL expect_failed server={name}");
                    self.0.borrow_mut().failed += 1;
                }
            }
            PanelStep::Session => {
                let found = view.update(cx, |this, cx| {
                    let group = this
                        .resources
                        .entries()
                        .iter()
                        .find(|entry| matches!(entry.group, Group::Session(_)))
                        .map(|entry| entry.group.clone());
                    if let Some(group) = &group {
                        this.select_group(group, cx);
                    }
                    group.is_some()
                });
                if !found {
                    println!("PANEL expect_failed session");
                    self.0.borrow_mut().failed += 1;
                }
            }
            PanelStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            PanelStep::Until(key, value) => {
                self.0.borrow_mut().until = Some((key.clone(), value.clone(), 0));
            }
            PanelStep::Wait(_) | PanelStep::Dump | PanelStep::Quit => {}
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                PanelStep::Wait(frames) => frames,
                PanelStep::Expect(..) | PanelStep::Until(..) => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(
            step,
            PanelStep::Wait(_) | PanelStep::Expect(..) | PanelStep::Until(..)
        ) {
            let line = report(&view, window, cx);
            println!("PANEL step={} {line}", format!("{step:?}").replace(' ', ""));
            self.check(&line);
        }
        if step == PanelStep::Quit {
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
                println!("PANEL expect_failed key={key} want={want} got={got}");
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
        println!("PANEL failed={}", state.failed);
        println!("PANEL done");
    }
}

fn action_word(action: ServerAction) -> &'static str {
    match action {
        ServerAction::Restart => "restart",
        ServerAction::Stop => "stop",
        ServerAction::Release => "release",
    }
}

fn tab_name(tab: Option<Tab>) -> &'static str {
    match tab {
        Some(Tab::Mcp) => "mcp",
        Some(Tab::Resources) => "resources",
        Some(Tab::Browser) => "browser",
        None => "-",
    }
}

/// The actual tab and focused control after a palette or keyboard action.
pub(crate) fn browser_report(view: &Entity<SidePanelView>, window: &Window, cx: &App) -> String {
    let panel = view.read(cx);
    let tab = tab_name(panel.host().shown());
    let runtime = crate::compat::browser::state_name(panel.compat.read(cx).model());
    let stack = window.context_stack();
    let header = stack
        .iter()
        .filter(|c| c.contains("SidePanelTabs"))
        .find_map(|c| c.get("header"))
        .map_or("-", |s| s.as_ref());
    let control = stack
        .iter()
        .filter(|c| c.contains("BrowserRuntimeControl"))
        .find_map(|c| c.get("control"))
        .map_or("-", |s| s.as_ref());
    let preview_rows = panel
        .preview
        .rows()
        .map_or_else(|| "-".to_owned(), |rows| rows.to_string());
    let preview_focused = stack
        .iter()
        .any(|context| context.contains("PreviewConfigList"));
    let launch_details = stack
        .iter()
        .filter(|c| c.contains("BrowserRuntimeControl"))
        .find_map(|c| c.get("details"))
        .map_or("-", |s| s.as_ref());
    let preview_visible = panel.page_visible();
    let preview_pick_ready = panel.preview.pick_ready();
    let preview_stage = panel.preview.page_stage();
    let preview_running = panel.preview.running_port().is_some();
    let preview_review_held = panel.preview.held_review().is_some();
    let preview_preset = match panel.preview.page_preset() {
        Some(navak_ipc::PreviewViewport::Responsive) => "responsive",
        Some(navak_ipc::PreviewViewport::Phone) => "phone",
        Some(navak_ipc::PreviewViewport::Tablet) => "tablet",
        None => "-",
    };
    let preview_reloads = panel.preview.page_reloads();
    let preview_restarts = panel.preview.server_restarts();
    let (location, back, forward, editing, rejected) = panel.preview.navigation_status();
    let (tabs, active_tab) = panel.preview.tab_position();
    let recording = panel.preview.recording_status();
    format!(
        "panel_tab={tab} runtime={runtime} header={header} runtime_control={control} launch_details={launch_details} preview_focused={preview_focused} preview_rows={preview_rows} preview_running={preview_running} preview_review_held={preview_review_held} preview_visible={preview_visible} preview_pick_ready={preview_pick_ready} preview_stage={preview_stage} preview_preset={preview_preset} preview_reloads={preview_reloads} preview_restarts={preview_restarts} location={location} back={back} forward={forward} editing={editing} rejected={rejected} tabs={tabs} active_tab={active_tab} recording={recording}"
    )
}

/// The state in one line: no message text, names of servers and processes
/// only.
pub fn report(view: &Entity<SidePanelView>, window: &Window, cx: &App) -> String {
    let this = view.read(cx);
    let open = tab_name(this.host().shown());
    let runtime = crate::compat::browser::state_name(this.compat.read(cx).model());
    let focus = if this.confirm_focus.is_focused(window) {
        "confirm"
    } else if this.focus_handle.contains_focused(window, cx) {
        "panel"
    } else {
        "other"
    };
    let mcp = this.mcp();
    let list = match mcp.list_state() {
        ListState::Unknown => "unknown".to_owned(),
        ListState::Ready => "ready".to_owned(),
        ListState::Failed(error) => format!("failed({error:?})"),
    };
    let summary = mcp
        .summary()
        .map_or_else(|| "-".to_owned(), |(ok, n)| format!("{ok}/{n}"));
    let row = mcp.selected().and_then(|name| mcp.row(name));
    let server = mcp.selected().map_or("-", |name| name.as_str());
    let state = row.map_or_else(
        || "-".to_owned(),
        |row| format!("{:?}", row.status.state).to_lowercase(),
    );
    let running = row
        .and_then(|row| row.running)
        .map_or("-", |running| action_word(running.action));
    let outcome = row.and_then(|row| row.outcome).map_or_else(
        || "-".to_owned(),
        |outcome| match outcome {
            Outcome::Done(action) => format!("done({})", action_word(action)),
            Outcome::NotHeld => "not_held".to_owned(),
            Outcome::Failed(action, error) => format!("failed({},{error:?})", action_word(action)),
        },
    );
    // Seconds until a server in back-off is tried again, as its row says.
    let countdown = row
        .and_then(|row| {
            crate::mcp_panel::McpPanel::countdown(row, crate::side_panel::view::now_ms())
        })
        .map_or_else(|| "-".to_owned(), |left| left.to_string());
    let journal = mcp.journal();
    let expanded = mcp.expanded().map_or("-", |name| name.as_str());
    let profiles = mcp.profiles().map_or(0, |profiles| profiles.profiles.len());
    let connection = mcp.visible_connection_status();
    let import = match mcp.claude_import() {
        ClaudeImport::Idle if mcp.can_open_import() => "ready",
        ClaudeImport::Idle => "idle",
        ClaudeImport::Listing(_) => "listing",
        ClaudeImport::Listed(_) => "listed",
        ClaudeImport::Importing(..) => "importing",
        ClaudeImport::Done(_) => "done",
        ClaudeImport::Failed(_) => "failed",
    };
    let resources = this.resources();
    let group = match resources.selected() {
        Some(Group::Session(id)) => format!("session:{}", id.0),
        Some(Group::Mcp(name)) => format!("mcp:{}", name.as_str()),
        Some(Group::Engine) => "engine".to_owned(),
        None => "-".to_owned(),
    };
    let session = match resources.selected() {
        Some(Group::Session(id)) => Some(id.clone()),
        _ => None,
    };
    let res_running = session
        .as_ref()
        .and_then(|id| resources.running(id))
        .map_or("-", |act| match act {
            SessionAct::Sleep => "sleep",
            SessionAct::Kill => "kill",
        });
    let res_outcome = resources
        .last_action()
        .and_then(|(_, outcome)| outcome)
        .map_or_else(
            || "-".to_owned(),
            |outcome| match outcome {
                ActOutcome::Slept => "slept".to_owned(),
                ActOutcome::Killed(killed) => format!("killed({killed:?})").to_lowercase(),
                ActOutcome::Failed(act, error) => {
                    format!("failed({act:?},{error:?})").to_lowercase()
                }
            },
        );
    let fresh = match resources.freshness(crate::side_panel::view::now_ms()) {
        Freshness::Loading => "loading",
        Freshness::Fresh => "fresh",
        Freshness::Stale { .. } => "stale",
    };
    let sessions = resources
        .entries()
        .iter()
        .filter(|entry| matches!(entry.group, Group::Session(_)))
        .count();
    format!(
        "open={open} runtime={runtime} focus={focus} mcp={list} summary={summary} servers={} server={server} state={state} \
         countdown={countdown} running={running} outcome={outcome} expanded={expanded} journal={} profiles={profiles} import={import} connection={connection:?} \
         polls={} groups={} sessions={sessions} lines={} sort={:?} group={group} fresh={fresh} \
         confirming={} confirm_on={} res_running={res_running} res_outcome={res_outcome} panel_focus={} at={}",
        mcp.servers().len(),
        journal.calls.len(),
        resources.polls(),
        resources.entries().len(),
        resources.lines().len(),
        resources.sort(),
        resources.confirming().is_some() || resources.confirming_process().is_some(),
        if this.confirm_on_kill { "kill" } else { "cancel" },
        this.focus_handle.is_focused(window),
        crate::side_panel::view::now_ms(),
    )
    .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_of_steps_parses_and_every_key_does() {
        assert_eq!(
            PanelStep::parse_chain(
                "key:ctrl-alt-m,until:mcp=ready,server:github,wait:2,session,quit"
            ),
            Ok(vec![
                PanelStep::Key("ctrl-alt-m"),
                PanelStep::Until("mcp".to_owned(), "ready".to_owned()),
                PanelStep::Server("github".to_owned()),
                PanelStep::Wait(2),
                PanelStep::Session,
                PanelStep::Quit,
            ])
        );
        assert_eq!(PanelStep::parse_chain("key:ctrl-x"), Err(ChainError(1)));
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
        for entry in super::super::KEYS {
            assert!(KEYS.contains(&entry.keys), "{}", entry.keys);
        }
    }
}
