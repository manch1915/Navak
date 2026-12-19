//! Updates in the window: a quiet mark in the status bar, three palette commands and
//! the confirmation before a restart.
//!
//! Nothing here runs before the first frame: [`UpdateView::start`] is called with the
//! engine link, reads `config.toml` and the marker of a previous update on a background
//! thread, and starts the service thread only when updates are on. No dialog opens at
//! start and focus is never taken: results come as the status bar mark and notifications.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    Context, Div, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    Task, Window, div,
};

use super::after::{self, After};
use super::apply::{ApplyJob, LOG_NAME, Launched, RollbackJob};
use super::census::{Census, TURN_WAIT_SECS};
use super::probe::{AFTER_APPLY_ARGS, UpdateProbe, UpdateStep};
use super::service::{Event, Job, Service, ServiceConfig};
use super::settings::{Settings, address_allowed};
use super::{
    ApplyRefusal, CheckRefusal, Checked, Failure, Phase, PreparedUpdate, UpdateModel,
    current_version, keys,
};
use crate::engine::LinkState;
use crate::i18n::Strings;
use crate::install_layout::Layout;
use crate::theme::NavakTokens;

gpui_kit::actions!(
    update,
    [
        /// Checks for a new version of Navak now.
        CheckForUpdates,
        /// Restarts Navak in the downloaded version, after a confirmation.
        RestartAndUpdate,
        /// Goes back to the previous version after a failed update.
        RevertUpdate,
    ]
);

/// How often the view looks at its timers while waiting for the new engine.
const WATCH_TICK: Duration = Duration::from_secs(1);
/// How often it looks whether an automatic check is due.
const IDLE_TICK: Duration = Duration::from_secs(30);

/// What the background read at start found.
#[derive(Debug)]
struct Loaded {
    settings: Settings,
    updates_dir: Option<PathBuf>,
    marker: Option<after::Marker>,
    layout: Option<Layout>,
    rollback: Option<PathBuf>,
}

impl Loaded {
    fn read() -> Self {
        let layout = Layout::of_this_process();
        let rollback = layout
            .as_ref()
            .and_then(|layout| after::find_rollback(&layout.packages_dir(), &current_version()));
        match navak_core::paths::Paths::from_env() {
            Ok(paths) => {
                let updates_dir = navak_update::updates_dir(&paths);
                Self {
                    settings: Settings::read(&paths.config_file()),
                    marker: after::take_marker(&updates_dir),
                    updates_dir: Some(updates_dir),
                    layout,
                    rollback,
                }
            }
            Err(error) => {
                tracing::warn!(%error, "no data folder; updates are off");
                Self {
                    settings: Settings::unreadable(),
                    updates_dir: None,
                    marker: None,
                    layout,
                    rollback,
                }
            }
        }
    }
}

/// Updates in the window.
pub struct UpdateView {
    strings: &'static Strings,
    model: UpdateModel,
    after: After,
    settings: Option<Settings>,
    layout: Option<Layout>,
    updates_dir: Option<PathBuf>,
    rollback: Option<PathBuf>,
    service: Option<Service>,
    started: bool,
    /// The user asked for the running check: its outcome becomes a notification.
    manual: bool,
    /// The census was asked for a confirmation.
    confirming: bool,
    /// The package being handed to `Update.exe`.
    applying: Option<PreparedUpdate>,
    /// `Update.exe` runs; held until the window exits.
    launched: Option<Launched>,
    engine_version: Option<String>,
    probe: Option<UpdateProbe>,
    /// The probe step under way.
    probe_step: Option<UpdateStep>,
    _load: Option<Task<()>>,
    _events: Option<Task<()>>,
    _ticker: Option<Task<()>>,
}

impl UpdateView {
    /// A view that has read nothing yet.
    pub fn new(strings: &'static Strings, probe: Option<UpdateProbe>) -> Self {
        let settings = Settings::from_config(&navak_core::config::UpdateConfig::default());
        Self {
            strings,
            model: UpdateModel::new(&settings, false, false, Instant::now()),
            after: After::Nothing,
            settings: None,
            layout: None,
            updates_dir: None,
            rollback: None,
            service: None,
            started: false,
            manual: false,
            confirming: false,
            applying: None,
            launched: None,
            engine_version: None,
            probe,
            probe_step: None,
            _load: None,
            _events: None,
            _ticker: None,
        }
    }

    /// Arms the `--update-act` steps; they run once the settings are read.
    pub fn arm(&mut self, probe: Option<UpdateProbe>) {
        if probe.is_some() {
            self.probe = probe;
        }
    }

    /// The model, for tests and probes.
    pub fn model(&self) -> &UpdateModel {
        &self.model
    }

    /// Reads the settings and the marker of a previous update in the background, then
    /// starts what they call for. Call it after the first frame; later calls do nothing.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.started, true) {
            return;
        }
        self._load = Some(cx.spawn_in(window, async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { Loaded::read() })
                .await;
            let _ = this.update_in(cx, |this, window, cx| this.loaded(loaded, window, cx));
        }));
    }

    fn loaded(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        let keys = keys::trusted_keys();
        self.model = UpdateModel::new(
            &loaded.settings,
            keys.is_some(),
            loaded.layout.is_some(),
            Instant::now(),
        );
        self.after = After::classify_now(loaded.marker, &current_version());
        self.layout = loaded.layout;
        self.updates_dir = loaded.updates_dir;
        self.rollback = loaded.rollback;
        if let Some(version) = self.engine_version.clone() {
            self.after.engine_answered(&version);
        }
        self.report_after(window, cx);
        if let (Some(keys), Some(updates_dir), Phase::Idle) =
            (keys, self.updates_dir.clone(), self.model.phase())
        {
            let config = ServiceConfig {
                manifest_url: loaded.settings.manifest_url().to_owned(),
                keys,
                current: current_version(),
                updates_dir,
                limits: navak_update::DownloadLimits {
                    require_https: !keys::ALLOW_LOOPBACK_HTTP,
                    ..navak_update::DownloadLimits::default()
                },
                pipe_name: navak_ipc::pipe_name(),
            };
            match Service::spawn(config) {
                Ok((service, mut events)) => {
                    self.service = Some(service);
                    self._events = Some(cx.spawn_in(window, async move |this, cx| {
                        while let Some(event) = events.recv().await {
                            if this
                                .update_in(cx, |this, window, cx| this.event(event, window, cx))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }));
                }
                Err(error) => tracing::error!(%error, "cannot start the update thread"),
            }
        }
        self.settings = Some(loaded.settings);
        self.start_ticker(window, cx);
        cx.notify();
        self.probe_continue(window, cx);
    }

    fn start_ticker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.service.is_some() || matches!(self.after, After::Watching { .. });
        if !wanted {
            return;
        }
        self._ticker = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(every) = this.update(cx, |this, _| this.tick_every()) else {
                    break;
                };
                cx.background_executor().timer(every).await;
                if this
                    .update_in(cx, |this, window, cx| this.tick(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn tick_every(&self) -> Duration {
        if matches!(self.after, After::Watching { .. }) {
            WATCH_TICK
        } else {
            IDLE_TICK
        }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rollback = self.rollback.clone();
        if self.after.tick(Instant::now(), || rollback) {
            self.report_after(window, cx);
            cx.notify();
        }
        if self.model.is_due(Instant::now()) {
            self.begin_check(false, window, cx);
        }
    }

    /// The engine link changed: after an update, an answering engine of the new version
    /// ends the wait.
    pub fn link_changed(&mut self, link: &LinkState, window: &mut Window, cx: &mut Context<Self>) {
        if let LinkState::Connected { engine_version } = link {
            self.engine_version = Some(engine_version.clone());
            if self.after.engine_answered(engine_version) {
                self.report_after(window, cx);
                cx.notify();
            }
        }
    }

    // --- Commands ------------------------------------------------------------------

    /// "Check for updates".
    pub fn check_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_check(true, window, cx);
    }

    fn begin_check(&mut self, manual: bool, window: &mut Window, cx: &mut Context<Self>) {
        let strings = &self.strings.update;
        match self.model.begin_check(Instant::now(), manual) {
            Ok(()) => {}
            Err(refusal) => {
                if manual {
                    let text = match refusal {
                        CheckRefusal::Off(off) => strings.off(off).to_owned(),
                        CheckRefusal::Busy => strings.busy.to_owned(),
                        CheckRefusal::TooSoon(wait) => strings
                            .too_soon
                            .replace("{n}", &wait.as_secs().max(1).to_string()),
                    };
                    self.probe_line(&format!("checked refused {refusal:?}"));
                    notify(window, cx, text);
                    self.probe_continue(window, cx);
                }
                return;
            }
        }
        self.manual = manual;
        let allowed = self
            .settings
            .as_ref()
            .is_some_and(|s| address_allowed(s.manifest_url(), keys::ALLOW_LOOPBACK_HTTP));
        let sent = match (&self.service, allowed) {
            (_, false) => Err(Failure::Address),
            (Some(service), true) => service.send(Job::Check),
            (None, true) => Err(Failure::Stopped),
        };
        if let Err(failure) = sent {
            self.event(Event::Checked(Err(failure)), window, cx);
        }
        cx.notify();
    }

    /// "Restart and update".
    pub fn restart_and_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let strings = &self.strings.update;
        let refusal = match self.model.ready_to_apply() {
            Ok(_) => None,
            Err(ApplyRefusal::NotInstalled(version)) => {
                Some(strings.not_installed.replace("{v}", &version.to_string()))
            }
            Err(ApplyRefusal::Busy) => Some(strings.busy.to_owned()),
            Err(ApplyRefusal::NotReady) => Some(match self.model.phase() {
                Phase::Off(off) => strings.off(*off).to_owned(),
                _ => strings.not_ready.to_owned(),
            }),
        };
        if let Some(text) = refusal {
            self.probe_line("apply refused");
            notify(window, cx, text);
            self.probe_continue(window, cx);
            return;
        }
        match self.service.as_ref().map(|s| s.send(Job::Census)) {
            Some(Ok(())) => self.confirming = true,
            _ => self.confirm(None, window, cx),
        }
    }

    /// "Revert to the previous version".
    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let log = self.log_text();
        let package = match &self.after {
            After::EngineNotBack {
                rollback: Some(package),
                ..
            } => package.clone(),
            _ => {
                notify(
                    window,
                    cx,
                    self.strings.update.rollback_none.replace("{log}", &log),
                );
                return;
            }
        };
        let (Some(layout), Some(updates_dir)) = (self.layout.clone(), self.updates_dir.clone())
        else {
            notify(
                window,
                cx,
                self.strings.update.rollback_none.replace("{log}", &log),
            );
            return;
        };
        let job = RollbackJob {
            layout,
            package,
            updates_dir,
            pid: std::process::id(),
        };
        let task = cx
            .background_executor()
            .spawn(async move { super::apply::launch_rollback(&job) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.event(Event::RolledBack(outcome), window, cx);
            });
        })
        .detach();
    }

    fn confirm(&mut self, census: Option<Census>, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(prepared) = self.model.ready_to_apply() else {
            return;
        };
        let version = prepared.version.to_string();
        if self.probe.is_some() {
            match census {
                Some(c) => {
                    self.probe_line(&format!(
                        "census turns={} queued={}",
                        c.running_turns, c.queued
                    ));
                }
                None => self.probe_line("census unknown"),
            }
            self.confirmed(cx);
            return;
        }
        let s = &self.strings.update;
        let mut lines = Vec::new();
        match census {
            Some(c) if c.running_turns > 0 => lines.push(
                s.confirm_turns
                    .replace("{n}", &c.running_turns.to_string())
                    .replace("{s}", &TURN_WAIT_SECS.to_string()),
            ),
            Some(_) => lines.push(s.confirm_no_turns.to_owned()),
            None => lines.push(s.confirm_unknown.to_owned()),
        }
        if let Some(c) = census {
            lines.push(s.confirm_queue.replace("{n}", &c.queued.to_string()));
        }
        lines.push(s.confirm_restart.to_owned());
        let title = s.confirm_title.replace("{v}", &version);
        let (ok, cancel) = (s.confirm_ok, s.confirm_cancel);
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let this = this.clone();
            dialog
                .title(title.clone())
                .child(
                    v_flex()
                        .gap_2()
                        .children(lines.iter().map(|line| div().child(line.clone()))),
                )
                .footer(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("update-cancel")
                                .label(cancel)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("update-confirm").primary().label(ok).on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                                if let Some(this) = this.upgrade() {
                                    this.update(cx, |this, cx| this.confirmed(cx));
                                }
                            },
                        )),
                )
        });
    }

    fn confirmed(&mut self, cx: &mut Context<Self>) {
        let Ok(prepared) = self.model.ready_to_apply().cloned() else {
            return;
        };
        let (Some(layout), Some(updates_dir), Some(service)) =
            (self.layout.clone(), self.updates_dir.clone(), &self.service)
        else {
            return;
        };
        let restart_args = if self.probe.is_some() {
            AFTER_APPLY_ARGS.iter().map(|a| (*a).to_owned()).collect()
        } else {
            Vec::new()
        };
        let job = ApplyJob {
            prepared: prepared.clone(),
            layout,
            updates_dir,
            from: current_version(),
            pid: std::process::id(),
            restart_args,
        };
        if service.send(Job::Apply(Box::new(job))).is_ok() {
            self.model.applying();
            self.applying = Some(prepared);
        }
        cx.notify();
    }

    // --- Events --------------------------------------------------------------------

    fn event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        let s = &self.strings.update;
        match event {
            Event::Progress { version, progress } => self.model.progress(version, progress),
            Event::Checked(outcome) => {
                let manual = std::mem::take(&mut self.manual);
                let line = match &outcome {
                    Ok(Checked::UpToDate) => "checked up-to-date".to_owned(),
                    Ok(Checked::Ready(p)) => format!("checked ready {}", p.version),
                    Err(failure) => format!("checked failed {}", failure_name(failure)),
                };
                if manual && matches!(outcome, Ok(Checked::UpToDate)) {
                    notify(
                        window,
                        cx,
                        s.up_to_date.replace("{v}", env!("CARGO_PKG_VERSION")),
                    );
                }
                self.model.checked(outcome);
                self.probe_line(&line);
                self.probe_continue(window, cx);
            }
            Event::Census(census) => {
                if std::mem::take(&mut self.confirming) {
                    self.confirm(census, window, cx);
                }
            }
            Event::Applied(Ok(launched)) => {
                let version = self
                    .applying
                    .as_ref()
                    .map(|p| p.version.to_string())
                    .unwrap_or_default();
                self.probe_line(&format!("applying {version}"));
                self.launched = Some(launched);
                // `Update.exe` waits for this process to exit.
                cx.quit();
            }
            Event::Applied(Err(failure)) | Event::RolledBack(Err(failure)) => {
                let rollback = self.applying.is_none();
                if let Some(prepared) = self.applying.take() {
                    self.model.apply_failed(&failure, prepared);
                }
                let reason = s.reason(&failure, &self.log_text());
                let template = if rollback {
                    s.rollback_failed
                } else {
                    s.apply_failed
                };
                self.probe_line(&format!("apply-failed {}", failure_name(&failure)));
                notify(window, cx, template.replace("{reason}", &reason));
                self.probe_continue(window, cx);
            }
            Event::RolledBack(Ok(launched)) => {
                self.probe_line("rolling-back");
                self.launched = Some(launched);
                cx.quit();
            }
        }
        cx.notify();
    }

    fn report_after(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = &self.strings.update;
        let log = self.log_text();
        let text = match &self.after {
            After::Nothing | After::Watching { .. } => None,
            After::Updated(v) => Some(s.updated.replace("{v}", &v.to_string())),
            After::NotApplied(v) => Some(
                s.not_applied
                    .replace("{v}", &v.to_string())
                    .replace("{log}", &log),
            ),
            After::EngineNotBack { to, rollback } => Some(match rollback {
                Some(_) => s.engine_not_back_rollback.replace("{v}", &to.to_string()),
                None => s
                    .engine_not_back_log
                    .replace("{v}", &to.to_string())
                    .replace("{log}", &log),
            }),
        };
        if let Some(text) = text {
            notify(window, cx, text);
        }
        if !matches!(self.after, After::Watching { .. })
            && self.probe_step == Some(UpdateStep::After)
        {
            let line = match &self.after {
                After::Updated(v) => format!("after updated {v}"),
                After::NotApplied(v) => format!("after not-applied {v}"),
                After::EngineNotBack { to, rollback } => {
                    format!("after engine-not-back {to} rollback={}", rollback.is_some())
                }
                _ => "after nothing".to_owned(),
            };
            self.probe_line(&line);
            self.probe_step = None;
            self.probe_continue(window, cx);
        }
    }

    fn log_text(&self) -> String {
        self.updates_dir
            .as_ref()
            .map(|dir| dir.join(LOG_NAME).display().to_string())
            .unwrap_or_else(|| LOG_NAME.to_owned())
    }

    // --- Probe ---------------------------------------------------------------------

    fn probe_line(&self, text: &str) {
        if let Some(probe) = &self.probe {
            probe.line(text);
        }
    }

    /// Runs the next probe step once the previous one has ended.
    fn probe_continue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(probe) = &mut self.probe else {
            return;
        };
        if self.settings.is_none() {
            return;
        }
        let Some(step) = probe.take_step() else {
            self.probe_step = None;
            return;
        };
        self.probe_step = Some(step);
        match step {
            UpdateStep::Check => self.begin_check(true, window, cx),
            UpdateStep::Apply => self.restart_and_update(window, cx),
            UpdateStep::After => {
                if !matches!(self.after, After::Watching { .. }) {
                    self.report_after(window, cx);
                }
            }
            UpdateStep::Quit => cx.quit(),
        }
    }

    // --- Drawing -------------------------------------------------------------------

    /// The status bar mark; empty when there is nothing to say.
    pub fn mark(&self, tokens: &NavakTokens) -> Div {
        let s = &self.strings.update;
        let text = match self.model.phase() {
            Phase::Checking if self.manual => Some(s.mark_checking.to_owned()),
            Phase::Downloading { version, progress } => Some(
                s.mark_downloading
                    .replace("{v}", &version.to_string())
                    .replace("{p}", &super::service::percent(*progress).to_string()),
            ),
            Phase::Ready(p) if self.layout.is_some() => {
                Some(s.mark_ready.replace("{v}", &p.version.to_string()))
            }
            Phase::Ready(p) => Some(s.mark_available.replace("{v}", &p.version.to_string())),
            Phase::Applying(v) => Some(s.mark_applying.replace("{v}", &v.to_string())),
            Phase::Failed(failure) => Some(
                s.mark_failed
                    .replace("{reason}", &s.reason(failure, &self.log_text())),
            ),
            _ => None,
        };
        let warning = match &self.after {
            After::EngineNotBack { to, .. } => {
                Some(s.mark_engine_not_back.replace("{v}", &to.to_string()))
            }
            _ => None,
        };
        match (warning, text) {
            (Some(warning), _) => div().text_color(tokens.attention.text).child(warning),
            (None, Some(text)) => div().text_color(tokens.text.secondary).child(text),
            (None, None) => div(),
        }
    }
}

impl UpdateView {
    /// What the settings screen shows of updates.
    pub fn summary(&self) -> Summary {
        summary_of(
            self.strings,
            self.model.phase(),
            &self.after,
            self.layout.is_some(),
            self.settings.as_ref().and_then(Settings::interval),
            &self.log_text(),
        )
    }
}

/// What the settings screen shows of updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// The running version.
    pub version: String,
    /// What the last check found, in words.
    pub status: String,
    /// The status calls for attention (a failure, an engine that did not
    /// come back).
    pub warning: bool,
    /// A check may be asked for: updates are on and none runs.
    pub can_check: bool,
    /// A downloaded version waits: "Restart and update" is offered.
    pub can_apply: bool,
    /// The new engine did not start and an earlier version is kept:
    /// "Revert to the previous version" is offered.
    pub can_revert: bool,
    /// How often updates are looked for; `None` when not automatically.
    pub interval: Option<Duration>,
}

/// [`UpdateView::summary`] from its parts: `installed` says the window
/// runs from an installation, `log` is `Update.exe`'s log.
pub fn summary_of(
    strings: &Strings,
    phase: &Phase,
    after: &After,
    installed: bool,
    interval: Option<Duration>,
    log: &str,
) -> Summary {
    let s = &strings.update;
    let version = current_version().to_string();
    let (mut status, mut warning) = match phase {
        Phase::Off(off) => (s.off(*off).to_owned(), false),
        Phase::Idle => (strings.settings.status_idle.to_owned(), false),
        Phase::Checking => (strings.settings.status_checking.to_owned(), false),
        Phase::UpToDate => (s.up_to_date.replace("{v}", &version), false),
        Phase::Downloading { version, progress } => (
            s.mark_downloading
                .replace("{v}", &version.to_string())
                .replace("{p}", &super::service::percent(*progress).to_string()),
            false,
        ),
        Phase::Ready(p) if installed => {
            (s.mark_ready.replace("{v}", &p.version.to_string()), false)
        }
        Phase::Ready(p) => (
            s.not_installed.replace("{v}", &p.version.to_string()),
            false,
        ),
        Phase::Applying(v) => (s.mark_applying.replace("{v}", &v.to_string()), false),
        Phase::Failed(failure) => (
            s.mark_failed.replace("{reason}", &s.reason(failure, log)),
            true,
        ),
    };
    let mut can_revert = false;
    if let After::EngineNotBack { to, rollback } = after {
        warning = true;
        can_revert = rollback.is_some();
        status = s.mark_engine_not_back.replace("{v}", &to.to_string());
    }
    Summary {
        version,
        status,
        warning,
        can_check: !matches!(
            phase,
            Phase::Off(_) | Phase::Checking | Phase::Downloading { .. } | Phase::Applying(_)
        ),
        can_apply: matches!(phase, Phase::Ready(_)) && installed,
        can_revert,
        interval: if matches!(phase, Phase::Off(_)) {
            None
        } else {
            interval
        },
    }
}

impl Render for UpdateView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Drawn by the window through [`UpdateView::mark`]; the entity holds state only.
        div()
    }
}

/// A short reason name for probe lines.
fn failure_name(failure: &Failure) -> String {
    match failure {
        Failure::Server(code) => format!("server-{code}"),
        Failure::UpdaterFailed { code } => format!("updater-failed-{}", code.unwrap_or(-1)),
        other => format!("{other:?}").to_lowercase(),
    }
}

fn notify(window: &mut Window, cx: &mut Context<UpdateView>, text: String) {
    window.push_notification(Notification::new().message(text), cx);
}

/// The commands on `element`, the window's root: they work wherever focus is.
pub fn window_keys(view: &gpui_kit::Entity<UpdateView>, element: Div) -> Div {
    let check = view.clone();
    let apply = view.clone();
    let revert = view.clone();
    element
        .on_action(move |_: &CheckForUpdates, window, cx| {
            check.update(cx, |this, cx| this.check_now(window, cx));
        })
        .on_action(move |_: &RestartAndUpdate, window, cx| {
            apply.update(cx, |this, cx| this.restart_and_update(window, cx));
        })
        .on_action(move |_: &RevertUpdate, window, cx| {
            revert.update(cx, |this, cx| this.revert(window, cx));
        })
}
