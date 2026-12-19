//! The compatibility check as the window shows it: the model's owner
//! ([`CompatView`]), which passes its calls out as [`CompatCommand`]s, and
//! the settings section ([`CompatSection`]) with the last check and "Check
//! now". The palette's "Check compatibility now" runs the same check.

use gpui_kit::component::{Icon, IconName, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div,
};
use navak_ipc::{CompatStatus, Event};

use super::{Compat, CompatAction, CompatProblem, WebViewRuntime};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::settings_view::SettingsView;
use crate::settings_view::section::{Section, SectionCx, group, row, row_button};
use crate::settings_view::strings::SettingsStrings;
use crate::theme::{TextRoleStyle as _, px_rems};
use crate::ui::ButtonKind;

pub(super) const WEBVIEW_DOWNLOAD_PAGE: &str =
    "https://developer.microsoft.com/microsoft-edge/webview2/#download-section";

gpui_kit::actions!(
    compat,
    [
        /// Runs the compatibility check of the agent CLI now.
        CheckCompat,
    ]
);

/// A call for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct CompatCommand(pub PanelRequest);

impl EventEmitter<CompatCommand> for CompatView {}

/// The model's owner. Draws nothing itself: the settings section does.
#[derive(Default)]
pub struct CompatView {
    pub(crate) model: Compat,
    runtime_probe: Option<Task<()>>,
}

impl CompatView {
    /// Nothing read.
    pub fn new() -> Self {
        Self::default()
    }

    /// The model.
    pub fn model(&self) -> &Compat {
        &self.model
    }

    /// Whether an answer is the check's.
    pub fn owns(request: RequestId) -> bool {
        Compat::owns(request)
    }

    /// Whether the window should hand `event` over.
    pub fn wants(event: &Event) -> bool {
        matches!(event, Event::CompatChecked(_))
    }

    /// Reads the status.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        if let Some(ask) = self.model.read() {
            cx.emit(CompatCommand(ask));
        }
    }

    pub(crate) fn check_runtime(&mut self, cx: &mut Context<Self>) {
        self.model.runtime = WebViewRuntime::Checking;
        let read = cx.background_spawn(async {
            if std::env::var("NAVAK_TEST_OFFSCREEN").as_deref() == Ok("1") {
                match std::env::var("NAVAK_TEST_WEBVIEW_RUNTIME").as_deref() {
                    Ok("missing") => return Ok(None),
                    Ok("unreadable") => return Err(std::io::ErrorKind::PermissionDenied.into()),
                    Ok("installed") => return Ok(Some("131.0.2903.99".to_owned())),
                    _ => {}
                }
            }
            #[cfg(windows)]
            {
                navak_win::webview_runtime::detect()
            }
            #[cfg(not(windows))]
            {
                std::io::Result::<Option<String>>::Err(std::io::ErrorKind::Unsupported.into())
            }
        });
        self.runtime_probe = Some(cx.spawn(async move |view, cx| {
            let result = read.await;
            let _ = view.update(cx, |view, cx| {
                view.model.runtime = result.into();
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// "Check now".
    pub fn check(&mut self, cx: &mut Context<Self>) {
        if let Some(ask) = self.model.check() {
            cx.emit(CompatCommand(ask));
        }
        cx.notify();
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        self.model.on_answer(request, outcome);
        cx.notify();
    }

    /// `compat.checked`.
    pub fn on_event(&mut self, event: &Event, cx: &mut Context<Self>) {
        if let Event::CompatChecked(status) = event {
            self.model.on_checked((**status).clone());
            cx.notify();
        }
    }
}

impl Render for CompatView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The check of a new window, with the subscription that takes its calls
/// to the bridge.
pub fn attach(cx: &mut Context<crate::window::MainWindow>) -> (Entity<CompatView>, Subscription) {
    let view = cx.new(|_| CompatView::new());
    let subscription = cx.subscribe(&view, |this, _, command: &CompatCommand, cx| {
        this.send_compat(command.0.clone(), cx);
    });
    (view, subscription)
}

/// The palette's command on `element`, the window's root.
pub fn window_keys(view: &Entity<CompatView>, element: Div) -> Div {
    let check = view.clone();
    element.on_action(move |_: &CheckCompat, _, cx| {
        check.update(cx, |this, cx| this.check(cx));
    })
}

impl crate::window::MainWindow {
    /// Passes a call of the check to the bridge; one that cannot go is
    /// answered "unavailable" at once.
    pub(crate) fn send_compat(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            let compat = self.compat.clone();
            cx.defer(move |cx| {
                compat.update(cx, |compat, cx| {
                    compat.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }
}

/// The last check in words, and whether it failed.
pub fn last_text(s: &super::strings::CompatStrings, status: &CompatStatus) -> (String, bool) {
    let Some(run) = &status.last else {
        return (s.never.to_owned(), false);
    };
    let when = crate::limits::words::clock(
        run.started_at,
        crate::limits::view::now_ms(),
        &jiff::tz::TimeZone::system(),
    );
    let text = if run.passed {
        s.passed.replace("{s}", &(run.took_ms / 1_000).to_string())
    } else if let Some(code) = run.exit_code {
        s.failed.replace("{code}", &code.to_string())
    } else {
        s.no_exit.to_owned()
    };
    (
        text.replace(
            "{version}",
            &crate::requests::display::label(&run.cli_version, 64),
        )
        .replace("{when}", &when),
        !run.passed,
    )
}

/// The settings section of the check.
pub struct CompatSection {
    strings: &'static Strings,
    view: Entity<CompatView>,
    watch: Option<Subscription>,
}

impl CompatSection {
    /// Reads and runs `view`.
    pub fn new(strings: &'static Strings, view: Entity<CompatView>) -> Self {
        Self {
            strings,
            view,
            watch: None,
        }
    }
}

impl Section for CompatSection {
    fn id(&self) -> &'static str {
        "compat"
    }

    fn icon(&self) -> Icon {
        Icon::new(IconName::CircleCheck)
    }

    fn title(&self, _: &SettingsStrings) -> &'static str {
        self.strings.compat.title
    }

    fn hint(&self, _: &SettingsStrings) -> &'static str {
        self.strings.compat.hint
    }

    fn options(&self, cx: &App) -> usize {
        self.view.read(cx).model.actions().count()
    }

    fn activate(&mut self, option: usize, _: &mut Window, cx: &mut Context<SettingsView>) {
        let action = self.view.read(cx).model.actions().nth(option);
        match action {
            Some(CompatAction::CheckCli) => self.view.update(cx, |view, cx| view.check(cx)),
            Some(CompatAction::RetryRuntime) => {
                self.view.update(cx, |view, cx| view.check_runtime(cx))
            }
            Some(CompatAction::OpenRuntimePage) => cx.open_url(WEBVIEW_DOWNLOAD_PAGE),
            None => {}
        }
    }

    fn shown(&mut self, _: &mut Window, cx: &mut Context<SettingsView>) {
        if self.watch.is_none() {
            self.watch = Some(cx.observe(&self.view, |_, _, cx| cx.notify()));
        }
        self.view.update(cx, |view, cx| {
            view.read(cx);
            view.check_runtime(cx);
        });
    }

    fn hidden(&mut self, _: &mut Window, _: &mut Context<SettingsView>) {
        self.watch = None;
    }

    fn render(
        &mut self,
        scx: &SectionCx,
        _window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let t = scx.tokens;
        let s = &self.strings.compat;
        let model = &self.view.read(cx).model;
        let version = model
            .status()
            .and_then(|status| status.cli_version.clone())
            .unwrap_or_else(|| s.version_unknown.to_owned());
        let (last, bad) = match (model.problem(), model.status()) {
            (Some(CompatProblem::Unsupported), _) => (s.unsupported.to_owned(), true),
            (Some(CompatProblem::NotConfigured), _) => (s.not_configured.to_owned(), true),
            (Some(CompatProblem::Failed(error)), _) => (
                s.call_failed.replace(
                    "{reason}",
                    crate::side_panel::view::reason(&self.strings.panels, error),
                ),
                true,
            ),
            (None, None) => (s.loading.to_owned(), false),
            (None, Some(status)) if !status.configured => (s.not_configured.to_owned(), true),
            (None, Some(status)) => last_text(s, status),
        };
        let running = model.running();
        let can = model.can_check();
        let tail = model
            .status()
            .and_then(|status| status.last.as_ref())
            .filter(|run| !run.passed && !run.output_tail.is_empty())
            .map(|run| {
                let count = run.output_tail.lines().count();
                let lines: Vec<&str> = run
                    .output_tail
                    .lines()
                    .skip(count.saturating_sub(8))
                    .collect();
                lines.join("\n")
            });
        let click = |action| {
            let view = self.view.clone();
            cx.listener(move |this, _: &gpui_kit::ClickEvent, window, cx| {
                let option = view
                    .read(cx)
                    .model
                    .actions()
                    .position(|item| item == action);
                if let Some(option) = option {
                    this.activate_option(option, window, cx);
                }
            })
        };
        let button = row_button(
            t,
            "settings-compat-check",
            ButtonKind::Secondary,
            if running { s.running } else { s.check_now },
            can && scx.focused(0),
        )
        .when(can, |b| b.on_click(click(CompatAction::CheckCli)))
        .when(!can, |b| b.opacity(0.55));
        let runtime_button = |action, label: &'static str, hint: &'static str, icon, role| {
            row_button(
                t,
                "settings-webview-action",
                ButtonKind::Ghost,
                label,
                model
                    .actions()
                    .position(|a| a == action)
                    .is_some_and(|i| scx.focused(i)),
            )
            .role(role)
            .aria_label(hint)
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(hint).build(window, cx)
            })
            .child(crate::ui::icon(icon, 14, t.text.secondary))
            .on_click(click(action))
            .into_any_element()
        };
        let (hint, control) = match &model.runtime {
            WebViewRuntime::Checking => (
                None,
                div()
                    .text_role(t.font.body)
                    .text_color(t.text.secondary)
                    .child(s.running)
                    .into_any_element(),
            ),
            WebViewRuntime::Installed(version) => (
                None,
                div()
                    .text_role(t.font.code)
                    .text_color(t.text.primary)
                    .child(crate::requests::display::label(version, 64))
                    .into_any_element(),
            ),
            WebViewRuntime::Missing => (
                Some(s.runtime_missing.into()),
                runtime_button(
                    CompatAction::OpenRuntimePage,
                    s.runtime_page,
                    s.runtime_page_hint,
                    IconName::ExternalLink,
                    Role::Link,
                ),
            ),
            WebViewRuntime::ReadFailed => (
                Some(s.runtime_read_failed.into()),
                runtime_button(
                    CompatAction::RetryRuntime,
                    s.runtime_retry,
                    s.runtime_retry_hint,
                    IconName::RefreshCw,
                    Role::Button,
                ),
            ),
        };
        v_flex()
            .gap(px_rems(16))
            .child(group(
                t,
                vec![
                    row(
                        t,
                        s.version,
                        None,
                        div()
                            .text_role(t.font.code)
                            .text_color(t.text.primary)
                            .child(crate::requests::display::label(&version, 64)),
                    )
                    .into_any_element(),
                    v_flex()
                        .w_full()
                        .px(px_rems(16))
                        .py(px_rems(12))
                        .gap(px_rems(6))
                        .child(
                            div()
                                .text_role(t.font.strong)
                                .text_color(t.text.primary)
                                .child(s.last),
                        )
                        .child(
                            div()
                                .max_w(px_rems(460))
                                .text_role(t.font.body)
                                .text_color(if bad {
                                    t.attention.text
                                } else {
                                    t.text.secondary
                                })
                                .child(last),
                        )
                        .children(tail.map(|tail| {
                            v_flex()
                                .gap(px_rems(4))
                                .pt(px_rems(4))
                                .child(
                                    div()
                                        .text_role(t.font.caption)
                                        .text_color(t.text.tertiary)
                                        .child(s.output),
                                )
                                .child(
                                    div()
                                        .text_role(t.font.code)
                                        .text_color(t.text.secondary)
                                        .child(crate::requests::display::label(&tail, 4096)),
                                )
                        }))
                        .child(div().pt(px_rems(6)).child(button))
                        .into_any_element(),
                    row(t, "WebView2", hint, control).into_any_element(),
                ],
            ))
            .into_any_element()
    }
}
