//! Launch configuration review and local server controls for the focused session's Browser tab.
mod embedded;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, RenderOnce, Role, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use navak_core::model::SessionId;
use navak_ipc::{
    PreviewConfigReply as Reply, PreviewEntry, PreviewIssue, PreviewProblem, PreviewRestartTarget,
    PreviewServerReply as ServerReply, PreviewServerRequest as ServerRequest, PreviewSource,
};
use std::time::{Duration, Instant};

use super::cards::CARDS_REQUESTS;
use super::strings::PanelStrings;
use crate::engine::{
    ActionError, MCP_PANEL_REQUESTS, PanelOp, PanelReply, PanelRequest, RequestId, TailRefusal,
};
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};

pub(crate) const PREVIEW_REQUESTS: u64 = CARDS_REQUESTS + (MCP_PANEL_REQUESTS - CARDS_REQUESTS) / 2;

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Loading(RequestId),
    Ready(Box<Reply>),
    Unsupported,
    Failed,
}

#[derive(Default)]
pub(crate) struct Preview {
    session: Option<SessionId>,
    next: u64,
    state: State,
    review: Option<Review>,
    server: Server,
    embedded: embedded::Embedded,
}

#[derive(Default)]
struct Server {
    state: Option<ServerReply>,
    pending: Option<(RequestId, ServerIntent)>,
    error: Option<ServerError>,
    needs_review: Option<String>,
    last_poll: Option<Instant>,
    restarts: u64,
}

enum ServerIntent {
    Status,
    Start(String),
    Restart(PreviewRestartTarget),
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ServerError {
    Unsupported,
    Changed,
    Unavailable,
}

impl Server {
    fn busy(&self) -> bool {
        matches!(
            self.pending,
            Some((
                _,
                ServerIntent::Start(_) | ServerIntent::Restart(_) | ServerIntent::Stop
            ))
        )
    }

    fn can_start(&self) -> bool {
        self.error.is_none()
            && !self.busy()
            && matches!(self.state, Some(ServerReply::Stopped | ServerReply::Failed))
    }

    fn restart_target(&self) -> Option<&PreviewRestartTarget> {
        match self.state.as_ref()? {
            ServerReply::Running { restart, .. } => restart.as_ref(),
            _ => None,
        }
    }

    fn run_id(&self) -> Option<&str> {
        self.restart_target().map(|target| target.run_id.as_str())
    }

    fn can_stop(&self) -> bool {
        if self.error.is_some() {
            return false;
        }
        match &self.pending {
            Some((_, ServerIntent::Start(_) | ServerIntent::Restart(_))) => true,
            Some((_, ServerIntent::Stop)) => false,
            _ => matches!(
                self.state,
                Some(ServerReply::Running { .. } | ServerReply::Starting)
            ),
        }
    }
}

struct Review {
    selection: String,
    operation: String,
    state: ReviewState,
}

#[derive(PartialEq, Eq)]
enum ReviewState {
    Waiting(RequestId),
    Held,
    Failed,
}

impl Preview {
    pub(crate) fn owns(id: RequestId) -> bool {
        (PREVIEW_REQUESTS..MCP_PANEL_REQUESTS).contains(&id.0)
    }

    pub(super) fn follow(&mut self, session: Option<SessionId>) -> bool {
        if session == self.session {
            return false;
        }
        self.session = session;
        self.hide();
        true
    }

    pub(super) fn hide(&mut self) {
        self.state = State::Idle;
        self.review = None;
        self.server = Server::default();
    }

    pub(super) fn read(&mut self) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        self.review = None;
        self.server = Server::default();
        self.next += 1;
        let request = RequestId(PREVIEW_REQUESTS + self.next);
        self.state = State::Loading(request);
        Some(PanelRequest {
            request,
            op: PanelOp::PreviewConfig(session),
        })
    }

    fn contains(&self, selection: &str) -> bool {
        matches!(&self.state, State::Ready(reply) if matches!(reply.as_ref(),
            Reply::Found {entries,..} if entries.iter().any(|entry| matches!(entry,
                PreviewEntry::Server {selection: Some(token),..} if token == selection))))
    }

    fn server_request(&mut self, intent: ServerIntent) -> Option<PanelRequest> {
        let session_id = self.session.clone()?;
        let op = match &intent {
            ServerIntent::Status if self.server.pending.is_none() => {
                ServerRequest::Status { session_id }
            }
            ServerIntent::Start(selection)
                if self.server.can_start() && self.contains(selection) =>
            {
                ServerRequest::Start {
                    session_id,
                    selection: selection.clone(),
                }
            }
            ServerIntent::Stop if self.server.can_stop() => ServerRequest::Stop { session_id },
            ServerIntent::Restart(target)
                if !self.server.busy()
                    && self.server.error.is_none()
                    && self.server.restart_target() == Some(target)
                    && self.contains(&target.selection) =>
            {
                ServerRequest::Restart {
                    session_id,
                    target: target.clone(),
                }
            }
            _ => return None,
        };
        self.next += 1;
        let request = RequestId(PREVIEW_REQUESTS + self.next);
        if matches!(intent, ServerIntent::Start(_) | ServerIntent::Restart(_)) {
            self.server.needs_review = None;
        }
        self.server.pending = Some((request, intent));
        Some(PanelRequest {
            request,
            op: PanelOp::PreviewServer(op),
        })
    }

    pub(super) fn server_status(&mut self) -> Option<PanelRequest> {
        self.server_request(ServerIntent::Status)
    }

    pub(super) fn poll_active(&mut self, now: Instant) -> Option<PanelRequest> {
        if !self.server.can_stop()
            || self
                .server
                .last_poll
                .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(5))
        {
            return None;
        }
        let request = self.server_status()?;
        self.server.last_poll = Some(now);
        Some(request)
    }

    pub(super) fn start(
        &mut self,
        displayed_session: &SessionId,
        selection: &str,
    ) -> Option<PanelRequest> {
        if self.session.as_ref() != Some(displayed_session) {
            return None;
        }
        self.server_request(ServerIntent::Start(selection.to_owned()))
    }

    pub(super) fn stop(&mut self, displayed_session: &SessionId) -> Option<PanelRequest> {
        if self.session.as_ref() != Some(displayed_session) {
            return None;
        }
        self.server_request(ServerIntent::Stop)
    }

    pub(super) fn restart(
        &mut self,
        session: &SessionId,
        target: &PreviewRestartTarget,
    ) -> Option<PanelRequest> {
        if self.session.as_ref() != Some(session) {
            return None;
        }
        self.server_request(ServerIntent::Restart(target.clone()))
    }

    pub(super) fn server_restarts(&self) -> u64 {
        self.server.restarts
    }

    pub(super) fn review(&mut self, selection: &str) -> Option<PanelRequest> {
        let session_id = self.session.clone()?;
        if !self.contains(selection) {
            return None;
        }
        let operation = match self.review.as_ref() {
            Some(Review {
                state: ReviewState::Waiting(_),
                ..
            }) => return None,
            Some(previous) if previous.selection == selection => {
                if previous.state == ReviewState::Held {
                    return None;
                }
                previous.operation.clone()
            }
            _ => crate::outbox::view::operation_prefix(),
        };
        self.next += 1;
        let request = RequestId(PREVIEW_REQUESTS + self.next);
        self.review = Some(Review {
            selection: selection.to_owned(),
            operation: operation.clone(),
            state: ReviewState::Waiting(request),
        });
        Some(PanelRequest {
            request,
            op: PanelOp::PreviewReview(navak_ipc::PreviewReviewRequest {
                session_id,
                selection: selection.to_owned(),
                operation_id: operation,
            }),
        })
    }

    pub(super) fn answer(&mut self, request: RequestId, result: Result<PanelReply, ActionError>) {
        if self
            .server
            .pending
            .as_ref()
            .is_some_and(|(id, _)| *id == request)
        {
            let pending = self.server.pending.take();
            match result {
                Ok(PanelReply::PreviewServer(ServerReply::NeedsReview)) => match pending {
                    Some((_, ServerIntent::Start(token))) => {
                        self.server.needs_review = Some(token);
                        self.server.state = Some(ServerReply::Stopped);
                    }
                    Some((_, ServerIntent::Restart(target))) => {
                        self.server.needs_review = Some(target.selection);
                    }
                    _ => {}
                },
                Ok(PanelReply::PreviewServer(state)) => {
                    if let (
                        Some((_, ServerIntent::Restart(old))),
                        ServerReply::Running {
                            restart: Some(current),
                            ..
                        },
                    ) = (&pending, &state)
                        && old.run_id != current.run_id
                    {
                        self.server.restarts = self.server.restarts.saturating_add(1);
                    }
                    // A routine poll of the same running process must keep the review prompt.
                    if !matches!(pending, Some((_, ServerIntent::Status)))
                        || self.server.state.as_ref() != Some(&state)
                    {
                        self.server.needs_review = None;
                    }
                    self.server.state = Some(state);
                    self.server.error = None;
                }
                Ok(PanelReply::TailRefused {
                    refusal: TailRefusal::Unsupported,
                    ..
                }) => self.server.error = Some(ServerError::Unsupported),
                Ok(PanelReply::TailRefused {
                    refusal: TailRefusal::Conflict,
                    ..
                }) => self.server.error = Some(ServerError::Changed),
                _ => self.server.error = Some(ServerError::Unavailable),
            }
            return;
        }
        if let Some(review) = &mut self.review
            && review.state == ReviewState::Waiting(request)
        {
            review.state = match result {
                Ok(PanelReply::PreviewReview(card)) if !card.id.is_empty() => ReviewState::Held,
                _ => ReviewState::Failed,
            };
            return;
        }
        if !matches!(self.state, State::Loading(current) if current == request) {
            return;
        }
        self.state = match result {
            Ok(PanelReply::PreviewConfig(config)) => State::Ready(config),
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::Unsupported,
                ..
            }) => State::Unsupported,
            _ => State::Failed,
        };
    }

    pub(super) fn rows(&self) -> Option<usize> {
        match &self.state {
            State::Ready(reply) => match reply.as_ref() {
                Reply::Found { entries, .. } => Some(entries.len()),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn held_review(&self) -> Option<&str> {
        self.review
            .as_ref()
            .filter(|r| r.state == ReviewState::Held)
            .map(|r| r.selection.as_str())
    }

    fn server_controls(
        &self,
        s: &PreviewStrings,
        t: &NavakTokens,
        compact: bool,
        session: SessionId,
        view: Entity<super::view::SidePanelView>,
    ) -> AnyElement {
        let state = &self.server;
        let message = match (
            state.error,
            state.pending.as_ref().map(|(_, action)| action),
            state.state.as_ref(),
        ) {
            (Some(ServerError::Unsupported), _, _) => s.controls_unsupported.into(),
            (Some(ServerError::Changed), _, _) => s.changed.into(),
            (Some(ServerError::Unavailable), _, _) => s.server_error.into(),
            (_, Some(ServerIntent::Stop), _) => s.stopping.into(),
            (_, Some(ServerIntent::Restart(_)), _) => s.restarting.into(),
            (_, Some(ServerIntent::Start(_)), _) | (_, _, Some(ServerReply::Starting)) => {
                s.starting.into()
            }
            (_, _, Some(ServerReply::Running { .. })) if state.needs_review.is_some() => {
                s.restart_review.into()
            }
            (_, _, Some(ServerReply::Running { .. })) if compact => s.running.into(),
            (_, _, Some(ServerReply::Running { port, .. })) => format!("{} · :{port}", s.running),
            (_, _, _) if state.needs_review.is_some() => s.requires_review.into(),
            (_, _, Some(ServerReply::Failed)) => s.run_failed.into(),
            (_, _, Some(ServerReply::Stopped | ServerReply::NeedsReview)) => s.stopped.into(),
            _ => s.checking.into(),
        };
        let line = h_flex()
            .id("preview-server-controls")
            .w_full()
            .gap(px_rems(4))
            .child(
                div()
                    .id("preview-server-state")
                    .role(Role::Status)
                    .flex_1()
                    .min_w_0()
                    .text_color(t.text.secondary)
                    .child(message),
            );
        let line = if let Some(target) = state.restart_target()
            && self.contains(&target.selection)
            && state.error.is_none()
        {
            let view = view.clone();
            let target = target.clone();
            let session = session.clone();
            line.child(
                Button::new("preview-server-restart")
                    .small()
                    .ghost()
                    .tab_stop(true)
                    .key_context("BrowserRuntimeControl control=restart")
                    .icon(IconName::RefreshCw)
                    .accessibility_label(s.restart)
                    .tooltip(s.restart)
                    .disabled(state.busy())
                    .on_click(move |_, _, cx| {
                        view.update(cx, |panel, cx| panel.restart_preview(&session, &target, cx))
                    }),
            )
        } else {
            line
        };
        let line = if matches!(
            state.error,
            Some(ServerError::Unavailable | ServerError::Changed)
        ) {
            line.child(
                Button::new("preview-refresh")
                    .small()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .label(s.refresh)
                    .accessibility_label(s.refresh)
                    .on_click(move |_, _, cx| {
                        view.update(cx, |panel, cx| panel.refresh_preview(cx))
                    }),
            )
        } else if state.can_stop() || matches!(state.pending, Some((_, ServerIntent::Stop))) {
            line.child(
                Button::new("preview-stop")
                    .small()
                    .ghost()
                    .icon(IconName::Square)
                    .label(s.stop)
                    .accessibility_label(s.stop_project)
                    .tooltip(s.stop_project)
                    .disabled(!state.can_stop())
                    .on_click(move |_, _, cx| {
                        view.update(cx, |panel, cx| panel.stop_preview(&session, cx))
                    }),
            )
        } else {
            line
        };
        line.into_any_element()
    }

    fn row(
        &self,
        index: usize,
        entry: &PreviewEntry,
        s: &PreviewStrings,
        view: &Entity<super::view::SidePanelView>,
    ) -> AnyElement {
        let (name, detail, token) = match entry {
            PreviewEntry::Server {
                name,
                port,
                selection,
            } => (name, format!("{} {port}", s.port), selection.as_deref()),
            PreviewEntry::Invalid { name, issue } => (name, s.issue(*issue).to_owned(), None),
        };
        let row = h_flex()
            .id(("preview-config-row", index))
            .role(Role::ListItem)
            .w_full()
            .gap(px_rems(4))
            .child(div().flex_1().min_w_0().child(format!("{name} · {detail}")));
        let (Some(token), Some(session)) = (token, self.session.as_ref()) else {
            return row.into_any_element();
        };
        let controls = self.server.error != Some(ServerError::Unsupported);
        let row = if controls {
            let view = view.clone();
            let selection = token.to_owned();
            let session = session.clone();
            let label = format!("{} · {name}", s.start);
            row.child(
                Button::new(("preview-start", index))
                    .tab_stop(true)
                    .key_context("BrowserRuntimeControl control=start")
                    .small()
                    .ghost()
                    .icon(IconName::Play)
                    .label(s.start)
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .disabled(!self.server.can_start())
                    .on_click(move |_, _, cx| {
                        view.update(cx, |panel, cx| {
                            panel.start_preview(&session, &selection, cx)
                        })
                    }),
            )
        } else {
            row
        };

        let held = self.held_review() == Some(token);
        let waiting = self
            .review
            .as_ref()
            .is_some_and(|r| matches!(r.state, ReviewState::Waiting(_)));
        let needs_review = self.server.needs_review.as_deref() == Some(token);
        let action = if held { s.outbox } else { s.review };
        let view = view.clone();
        let selection = token.to_owned();
        let review = Button::new(("preview-review", index))
            .tab_stop(true)
            .key_context("BrowserRuntimeControl control=review")
            .small()
            .icon(if held {
                IconName::ArrowRight
            } else {
                IconName::Search
            })
            .disabled(waiting)
            .accessibility_label(format!("{action} · {name}"))
            .tooltip(if held { s.outbox } else { s.review_hint })
            .on_click(move |_, window, cx| {
                view.update(cx, |panel, cx| {
                    if held {
                        panel.show_preview_outbox(window, cx);
                    } else {
                        panel.review_preview(&selection, cx);
                    }
                })
            });
        let review = if needs_review {
            review.primary().label(action)
        } else if held || !controls {
            review.ghost().label(action)
        } else {
            review.ghost()
        };
        row.child(review).into_any_element()
    }

    pub(super) fn render(
        &self,
        panel: &'static PanelStrings,
        t: &NavakTokens,
        scroll: &ScrollHandle,
        view: Entity<super::view::SidePanelView>,
    ) -> AnyElement {
        if let Some(target) = self.disclosure_target(self.page_visible()) {
            return LaunchDisclosure {
                target: target.clone(),
                panel,
                tokens: *t,
                scroll: scroll.clone(),
                view,
            }
            .into_any_element();
        }
        self.render_config(panel, t, scroll, view, None)
    }

    fn disclosure_target(&self, visible: bool) -> Option<&PreviewRestartTarget> {
        if !visible
            || self.session.is_none()
            || self.review.is_some()
            || self.server.needs_review.is_some()
            || self.server.error.is_some()
            || self.server.busy()
        {
            return None;
        }
        let State::Ready(config) = &self.state else {
            return None;
        };
        let Reply::Found {
            entries,
            truncated: false,
            ..
        } = config.as_ref()
        else {
            return None;
        };
        let [
            PreviewEntry::Server {
                port,
                selection: Some(selection),
                ..
            },
        ] = entries.as_slice()
        else {
            return None;
        };
        let ServerReply::Running {
            port: live_port,
            restart: Some(target),
        } = self.server.state.as_ref()?
        else {
            return None;
        };
        (live_port == port
            && !target.run_id.is_empty()
            && !selection.is_empty()
            && &target.selection == selection)
            .then_some(target)
    }

    fn render_config(
        &self,
        panel: &'static PanelStrings,
        t: &NavakTokens,
        scroll: &ScrollHandle,
        view: Entity<super::view::SidePanelView>,
        disclosure: Option<(bool, Button)>,
    ) -> AnyElement {
        let s = &panel.preview;
        let focus = t.border.focus;
        let scroll = scroll.clone();
        let region = v_flex()
            .id("browser-preview-config")
            .role(Role::Region)
            .aria_label(s.title)
            .key_context("PreviewConfigList")
            .tab_index(0)
            .tab_stop(true)
            .focus_visible(move |v| v.border_color(focus))
            .w_full()
            .flex_none()
            .mt(px_rems(8))
            .p(px_rems(6))
            .gap(px_rems(4))
            .border_1()
            .border_color(t.border.hairline)
            .rounded(t.radius.md)
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let mut offset = scroll.offset();
                let limit = scroll.max_offset().y;
                let page = scroll.bounds().size.height;
                offset.y = match event.keystroke.key.as_str() {
                    "up" => offset.y + px(28.0),
                    "down" => offset.y - px(28.0),
                    "pageup" => offset.y + page,
                    "pagedown" => offset.y - page,
                    "home" => px(0.0),
                    "end" => -limit,
                    _ => return,
                }
                .clamp(-limit, px(0.0));
                scroll.set_offset(offset);
                window.refresh();
                cx.stop_propagation();
            })
            .text_role(t.font.body)
            .text_color(t.text.primary);
        let compact = disclosure.as_ref().is_some_and(|(expanded, _)| !expanded);
        let region =
            region.children((!compact).then(|| div().text_role(t.font.strong).child(s.title)));
        let status = |text: &'static str| {
            div()
                .id("preview-config-status")
                .role(Role::Status)
                .text_color(t.text.secondary)
                .child(text)
        };
        let controls = self
            .session
            .clone()
            .map(|session| self.server_controls(s, t, compact, session, view.clone()));
        let region = match disclosure {
            Some((_, button)) => region.child(
                h_flex()
                    .w_full()
                    .gap(px_rems(4))
                    .child(div().flex_1().min_w_0().children(controls))
                    .child(button),
            ),
            None => region.children(controls),
        };
        if compact {
            return region.into_any_element();
        }
        let config = match &self.state {
            State::Idle => return region.child(status(s.choose)).into_any_element(),
            State::Loading(_) => return region.child(status(panel.loading)).into_any_element(),
            State::Unsupported => return region.child(status(s.unsupported)).into_any_element(),
            State::Failed => return region.child(status(s.failed)).into_any_element(),
            State::Ready(config) => config,
        };
        match config.as_ref() {
            Reply::Missing => region.child(status(s.missing)).into_any_element(),
            Reply::Problem { code } => region
                .child(status(match code {
                    PreviewProblem::Syntax => s.syntax,
                    PreviewProblem::TooLarge => s.too_large,
                    PreviewProblem::Unreadable => s.failed,
                }))
                .into_any_element(),
            Reply::Found {
                source,
                entries,
                truncated,
            } => {
                let region = region.child(super::view::caption(
                    t,
                    match source {
                        PreviewSource::NavakToml => "Navak TOML",
                        PreviewSource::ClaudeJson => "Claude JSON",
                    },
                ));
                if entries.is_empty() {
                    return region.child(status(s.empty)).into_any_element();
                }
                let rows = entries
                    .iter()
                    .enumerate()
                    .map(|(i, entry)| self.row(i, entry, s, &view));
                region
                    .child(
                        v_flex()
                            .id("preview-config-rows")
                            .role(Role::List)
                            .aria_label(s.title)
                            .gap(px_rems(2))
                            .children(rows),
                    )
                    .children(truncated.then(|| status(s.more)))
                    .children(
                        self.review
                            .as_ref()
                            .filter(|r| r.state == ReviewState::Failed)
                            .map(|_| status(s.review_failed)),
                    )
                    .into_any_element()
            }
        }
    }
}

// The disclosure lives only while the acknowledged page is visible in consecutive frames.
// Closing the page, changing sessions, or opening a review restores the default layout.
#[derive(IntoElement)]
struct LaunchDisclosure {
    target: PreviewRestartTarget,
    panel: &'static PanelStrings,
    tokens: NavakTokens,
    scroll: ScrollHandle,
    view: Entity<super::view::SidePanelView>,
}

impl RenderOnce for LaunchDisclosure {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state("preview-launch-details", cx, |_, _| {
            None::<PreviewRestartTarget>
        });
        let expanded = state.read(cx).as_ref() == Some(&self.target);
        let s = &self.panel.preview;
        let label = if expanded {
            s.hide_config
        } else {
            s.show_config
        };
        let toggle = Button::new("preview-launch-disclosure")
            .small()
            .ghost()
            .tab_stop(true)
            .key_context(if expanded {
                "BrowserRuntimeControl control=launch-details details=expanded"
            } else {
                "BrowserRuntimeControl control=launch-details details=collapsed"
            })
            .icon(if expanded {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            })
            .aria_expanded(expanded)
            .accessibility_label(label)
            .tooltip(label)
            .on_click(move |_, _, cx| {
                state.update(cx, |value, cx| {
                    *value = (!expanded).then(|| self.target.clone());
                    cx.notify();
                })
            });
        self.view.read(cx).preview.render_config(
            self.panel,
            &self.tokens,
            &self.scroll,
            self.view.clone(),
            Some((expanded, toggle)),
        )
    }
}

#[derive(Debug)]
pub(crate) struct PreviewStrings {
    open_page: &'static str,
    close_page: &'static str,
    opening_page: &'static str,
    page: &'static str,
    reload: &'static str,
    back: &'static str,
    forward: &'static str,
    address: &'static str,
    visit: &'static str,
    address_refused: &'static str,
    new_tab: &'static str,
    close_tab: &'static str,
    tab: &'static str,
    tab_refused: &'static str,
    record_start: &'static str,
    record_add: &'static str,
    record_save: &'static str,
    record_cancel: &'static str,
    record_frames: &'static str,
    record_saved: &'static str,
    record_copy_path: &'static str,
    record_failed: &'static str,
    record_expired: &'static str,
    record_uncertain: &'static str,
    responsive: &'static str,
    phone: &'static str,
    tablet: &'static str,
    reloading: &'static str,
    resizing: &'static str,
    pick: &'static str,
    cancel_pick: &'static str,
    reload_failed: &'static str,
    viewport_failed: &'static str,
    page_failed: &'static str,
    page_unsupported: &'static str,
    page_policy: &'static str,
    page_debug_port: &'static str,
    page_profile: &'static str,
    title: &'static str,
    show_config: &'static str,
    hide_config: &'static str,
    choose: &'static str,
    missing: &'static str,
    empty: &'static str,
    unsupported: &'static str,
    failed: &'static str,
    syntax: &'static str,
    too_large: &'static str,
    more: &'static str,
    review: &'static str,
    review_hint: &'static str,
    outbox: &'static str,
    review_failed: &'static str,
    start: &'static str,
    stop: &'static str,
    stop_project: &'static str,
    restart: &'static str,
    restarting: &'static str,
    restart_review: &'static str,
    starting: &'static str,
    stopping: &'static str,
    running: &'static str,
    stopped: &'static str,
    checking: &'static str,
    requires_review: &'static str,
    run_failed: &'static str,
    server_error: &'static str,
    changed: &'static str,
    controls_unsupported: &'static str,
    refresh: &'static str,
    port: &'static str,
    issues: [&'static str; 8],
}

impl PreviewStrings {
    fn issue(&self, issue: PreviewIssue) -> &'static str {
        self.issues[match issue {
            PreviewIssue::Name => 0,
            PreviewIssue::Command => 1,
            PreviewIssue::Port => 2,
            PreviewIssue::Directory => 3,
            PreviewIssue::Environment => 4,
            PreviewIssue::Address => 5,
            PreviewIssue::Readiness => 6,
            PreviewIssue::Invalid => 7,
        }]
    }
}

pub(super) const EN: PreviewStrings = PreviewStrings {
    show_config: "Show launch configuration",
    hide_config: "Hide launch configuration",
    open_page: "Open page in this panel",
    close_page: "Close page",
    opening_page: "Opening page…",
    page: "Local page",
    reload: "Reload page",
    back: "Back",
    forward: "Forward",
    address: "Edit project address",
    visit: "Open address",
    address_refused: "Could not open this address in the project.",
    new_tab: "New project tab",
    close_tab: "Close current tab",
    tab: "Tab",
    tab_refused: "Could not switch project tabs.",
    record_start: "Start GIF recording",
    record_add: "Add current frame",
    record_save: "Save GIF",
    record_cancel: "Cancel recording",
    record_frames: "Frames",
    record_saved: "GIF saved",
    record_copy_path: "Copy file path",
    record_expired: "Save expired before the GIF was created.",
    record_uncertain: "GIF save unconfirmed. Check the session’s recordings before saving again.",
    record_failed: "Could not record this preview. Start a new recording.",
    responsive: "Fit page to panel",
    phone: "Phone (375 × 812, touch)",
    tablet: "Tablet (768 × 1024, touch)",
    reloading: "Reloading page…",
    resizing: "Changing screen size…",
    pick: "Select element for message (Ctrl+Shift+S)",
    cancel_pick: "Cancel element selection (Esc)",
    reload_failed: "Could not reload the page.",
    viewport_failed: "Could not change the screen size.",
    page_failed: "Could not display the local page.",
    page_unsupported: "Opening pages requires engine protocol 1.51.",
    page_policy: "Windows policy overrides WebView2 startup settings.",
    page_debug_port: "The browser profile contains a debugging port marker.",
    page_profile: "Navak could not verify the browser profile.",
    title: "Project preview",
    choose: "Select a session to see its project configurations.",
    missing: "This project has no preview configuration.",
    empty: "The configuration contains no entries.",
    unsupported: "Preview configurations require engine protocol 1.47.",
    failed: "Could not read this project's preview configuration.",
    syntax: "The preview configuration has invalid syntax.",
    too_large: "The preview configuration is too large.",
    more: "Showing the first 24 entries.",
    review: "Review",
    review_hint: "Send the launch command to the outbox for review",
    outbox: "Open outbox",
    review_failed: "Could not confirm the review request. Refresh the list or try again.",
    start: "Start",
    stop: "Stop",
    stop_project: "Stop the project preview server",
    restart: "Restart the preview server",
    restarting: "Restarting server…",
    restart_review: "Server running. Restart requires approval.",
    starting: "Starting server…",
    stopping: "Stopping server…",
    running: "Server running",
    stopped: "Server stopped",
    checking: "Checking server status…",
    requires_review: "Approval required",
    run_failed: "Server failed",
    server_error: "Could not confirm server status",
    changed: "The server or configuration changed. Refresh the list.",
    controls_unsupported: "Server controls require engine protocol 1.50.",
    refresh: "Refresh",
    port: "local port",
    issues: [
        "Missing or duplicate name",
        "Invalid command",
        "Invalid port",
        "Invalid working directory",
        "Invalid environment variable",
        "Invalid local address",
        "Invalid readiness pattern",
        "Invalid configuration",
    ],
};

pub(super) const RU: PreviewStrings = PreviewStrings {
    show_config: "Показать настройки запуска",
    hide_config: "Скрыть настройки запуска",
    open_page: "Открыть страницу в панели",
    close_page: "Закрыть страницу",
    opening_page: "Открываем страницу…",
    page: "Локальная страница",
    reload: "Обновить страницу",
    back: "Назад",
    forward: "Вперёд",
    address: "Изменить адрес страницы проекта",
    visit: "Открыть адрес",
    address_refused: "Не удалось открыть этот адрес в проекте.",
    new_tab: "Новая вкладка проекта",
    close_tab: "Закрыть текущую вкладку",
    tab: "Вкладка",
    tab_refused: "Не удалось изменить вкладки проекта.",
    record_start: "Начать запись GIF",
    record_add: "Добавить текущий кадр",
    record_save: "Сохранить GIF",
    record_cancel: "Отменить запись",
    record_frames: "Кадров",
    record_expired: "Время сохранения истекло до создания GIF.",
    record_uncertain: "Сохранение GIF не подтверждено. Перед повтором проверьте записи сессии.",
    record_saved: "GIF сохранён",
    record_copy_path: "Скопировать путь к файлу",
    record_failed: "Не удалось записать предпросмотр. Начните новую запись.",
    responsive: "По размеру панели",
    phone: "Телефон (375 × 812, сенсорный экран)",
    tablet: "Планшет (768 × 1024, сенсорный экран)",
    reloading: "Обновляем страницу…",
    resizing: "Меняем размер экрана…",
    pick: "Выбрать элемент для сообщения (Ctrl+Shift+S)",
    cancel_pick: "Отменить выбор элемента (Esc)",
    reload_failed: "Не удалось обновить страницу.",
    viewport_failed: "Не удалось изменить размер экрана.",
    page_failed: "Не удалось показать локальную страницу.",
    page_unsupported: "Для просмотра страниц нужен протокол движка 1.51.",
    page_policy: "Параметры запуска WebView2 заданы политикой Windows.",
    page_debug_port: "В профиле браузера обнаружен маркер порта отладки.",
    page_profile: "Не удалось проверить профиль браузера.",
    title: "Предпросмотр проекта",
    choose: "Выберите сессию, чтобы увидеть конфигурации проекта.",
    missing: "В проекте нет конфигурации предпросмотра.",
    empty: "В конфигурации нет записей.",
    unsupported: "Для конфигураций предпросмотра нужен протокол движка 1.47.",
    failed: "Не удалось прочитать конфигурацию предпросмотра проекта.",
    syntax: "Синтаксическая ошибка в конфигурации предпросмотра.",
    too_large: "Файл конфигурации слишком велик.",
    more: "Показаны первые 24 записи.",
    review: "Проверить запуск",
    review_hint: "Показать команду запуска в «Исходящих»",
    outbox: "Открыть исходящие",
    review_failed: "Не удалось подтвердить создание карточки. Обновите список или повторите.",
    start: "Запустить",
    stop: "Остановить",
    stop_project: "Остановить сервер предпросмотра проекта",
    restart: "Перезапустить сервер предпросмотра",
    restarting: "Перезапускаем сервер…",
    restart_review: "Сервер работает. Для перезапуска нужно одобрение.",
    starting: "Сервер запускается…",
    stopping: "Сервер останавливается…",
    running: "Сервер работает",
    stopped: "Сервер остановлен",
    checking: "Проверка состояния сервера…",
    requires_review: "Требуется одобрение",
    run_failed: "Не удалось запустить сервер",
    server_error: "Не удалось проверить состояние сервера",
    changed: "Сервер или конфигурация изменились. Обновите список.",
    controls_unsupported: "Для управления сервером нужен протокол движка 1.50.",
    refresh: "Обновить",
    port: "локальный порт",
    issues: [
        "Имя отсутствует или повторяется",
        "Ошибка в команде",
        "Недопустимый порт",
        "Недопустимый рабочий каталог",
        "Ошибка в переменной окружения",
        "Недопустимый локальный адрес",
        "Ошибка в выражении готовности",
        "Ошибка в конфигурации",
    ],
};

#[cfg(test)]
mod tests {
    use super::*;
    fn selected() -> Preview {
        let mut preview = Preview::default();
        preview.follow(Some(SessionId("selected".into())));
        let ask = preview.read().expect("config");
        preview.answer(
            ask.request,
            Ok(PanelReply::PreviewConfig(Box::new(Reply::Found {
                source: PreviewSource::NavakToml,
                entries: vec![PreviewEntry::Server {
                    name: "Web".into(),
                    port: 3000,
                    selection: Some("selected-web".into()),
                }],
                truncated: false,
            }))),
        );
        preview
    }

    #[test]
    fn launch_details_collapse_only_for_one_reviewed_server_with_an_open_page() {
        let mut p = selected();
        let target = PreviewRestartTarget {
            run_id: "run1".into(),
            selection: "selected-web".into(),
        };
        let running = |port, target| ServerReply::Running {
            port,
            restart: Some(target),
        };
        p.server.state = Some(running(3000, target.clone()));
        assert_eq!(p.disclosure_target(true), Some(&target));
        assert!(p.disclosure_target(false).is_none());
        p.server.pending = Some((RequestId(1), ServerIntent::Status));
        assert_eq!(p.disclosure_target(true), Some(&target));
        p.server.pending = Some((RequestId(2), ServerIntent::Stop));
        assert!(p.disclosure_target(true).is_none());
        p.server.pending = None;
        p.server.state = Some(running(3001, target.clone()));
        assert!(p.disclosure_target(true).is_none());
        p.server.state = Some(running(
            3000,
            PreviewRestartTarget {
                selection: "other".into(),
                ..target.clone()
            },
        ));
        assert!(p.disclosure_target(true).is_none());
        p.server.state = Some(running(3000, target.clone()));
        p.server.needs_review = Some(target.selection.clone());
        assert!(p.disclosure_target(true).is_none());
        p.server.needs_review = None;
        for state in [
            ReviewState::Held,
            ReviewState::Waiting(RequestId(3)),
            ReviewState::Failed,
        ] {
            p.review = Some(Review {
                selection: target.selection.clone(),
                operation: String::new(),
                state,
            });
            assert!(p.disclosure_target(true).is_none());
        }
        p.review = None;
        p.server.error = Some(ServerError::Changed);
        assert!(p.disclosure_target(true).is_none());
        p.server.error = None;
        if let State::Ready(config) = &mut p.state
            && let Reply::Found { truncated, .. } = config.as_mut()
        {
            *truncated = true;
        }
        assert!(p.disclosure_target(true).is_none());
        if let State::Ready(config) = &mut p.state
            && let Reply::Found {
                entries, truncated, ..
            } = config.as_mut()
        {
            *truncated = false;
            entries.push(PreviewEntry::Invalid {
                name: "Other".into(),
                issue: PreviewIssue::Command,
            });
        }
        assert!(p.disclosure_target(true).is_none());
    }

    #[test]
    fn start_selects_one_row_and_project_stop_discards_an_older_status() {
        let mut preview = selected();
        assert!(
            preview
                .start(&SessionId("selected".into()), "selected-web")
                .is_none()
        );
        let status = preview.server_status().unwrap();
        preview.answer(
            status.request,
            Ok(PanelReply::PreviewServer(ServerReply::Stopped)),
        );
        assert!(
            preview
                .start(&SessionId("selected".into()), "another-row")
                .is_none()
        );
        assert!(
            preview
                .start(&SessionId("previous-pane".into()), "selected-web")
                .is_none()
        );
        let start = preview
            .start(&SessionId("selected".into()), "selected-web")
            .unwrap();
        assert!(
            matches!(start.op,PanelOp::PreviewServer(ServerRequest::Start{session_id,selection})
            if session_id.as_str()=="selected" && selection=="selected-web")
        );
        assert!(
            preview
                .start(&SessionId("selected".into()), "selected-web")
                .is_none()
        );
        preview.answer(
            start.request,
            Ok(PanelReply::PreviewServer(ServerReply::Running {
                port: 4871,
                restart: None,
            })),
        );
        let now = Instant::now();
        let poll = preview.poll_active(now).unwrap();
        assert!(preview.stop(&SessionId("previous-pane".into())).is_none());
        let stop = preview.stop(&SessionId("selected".into())).unwrap();
        assert!(
            matches!(stop.op,PanelOp::PreviewServer(ServerRequest::Stop{session_id}) if session_id.as_str()=="selected")
        );
        preview.answer(
            stop.request,
            Ok(PanelReply::PreviewServer(ServerReply::Stopped)),
        );
        preview.answer(
            poll.request,
            Ok(PanelReply::PreviewServer(ServerReply::Running {
                port: 4871,
                restart: None,
            })),
        );
        assert_eq!(preview.server.state, Some(ServerReply::Stopped));
        assert!(preview.stop(&SessionId("selected".into())).is_none());
    }

    #[test]
    fn restart_uses_the_displayed_running_entry_and_preserves_a_server_needing_approval() {
        let mut p = selected();
        let session = p.session.clone().unwrap();
        let target = |run: &str| PreviewRestartTarget {
            run_id: run.into(),
            selection: "selected-web".into(),
        };
        let running = |restart| ServerReply::Running {
            port: 4871,
            restart,
        };
        p.server.state = Some(running(None));
        assert!(p.restart(&session, &target("old")).is_none());
        p.server.state = Some(running(Some(target("old"))));
        assert!(
            p.restart(&SessionId("other".into()), &target("old"))
                .is_none()
        );
        assert!(p.restart(&session, &target("stale")).is_none());
        let poll = p.server_status().unwrap();
        let restart = p.restart(&session, &target("old")).unwrap();
        assert_eq!(
            restart.op,
            PanelOp::PreviewServer(ServerRequest::Restart {
                session_id: session.clone(),
                target: target("old"),
            })
        );
        assert!(p.restart(&session, &target("old")).is_none());
        p.answer(
            poll.request,
            Ok(PanelReply::PreviewServer(ServerReply::Stopped)),
        );
        p.answer(
            restart.request,
            Ok(PanelReply::PreviewServer(ServerReply::NeedsReview)),
        );
        assert_eq!(p.running_port(), Some(4871));
        assert!(p.server.can_stop());
        let poll = p.server_status().unwrap();
        p.answer(
            poll.request,
            Ok(PanelReply::PreviewServer(running(Some(target("old"))))),
        );
        assert_eq!(p.server.needs_review.as_deref(), Some("selected-web"));
        assert_eq!(p.server_restarts(), 0);
        let retry = p.restart(&session, &target("old")).unwrap();
        p.answer(
            retry.request,
            Ok(PanelReply::PreviewServer(running(Some(target("new"))))),
        );
        assert_eq!(p.server_restarts(), 1);
        assert!(p.server.needs_review.is_none());
        assert!(p.restart(&session, &target("old")).is_none());
        let request = p.restart(&session, &target("new")).unwrap();
        p.answer(
            request.request,
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::Conflict,
                message: String::new(),
            }),
        );
        assert_eq!(p.server.state, Some(running(Some(target("new")))));
        assert!(p.server.error == Some(ServerError::Changed));
        assert_eq!(p.server_restarts(), 1);
        assert!(p.restart(&session, &target("new")).is_none());
    }

    #[test]
    fn missing_approval_offers_the_same_review_and_a_late_start_cannot_change_another_session() {
        let mut preview = selected();
        let read = preview.server_status().unwrap();
        preview.answer(
            read.request,
            Ok(PanelReply::PreviewServer(ServerReply::Stopped)),
        );
        let start = preview
            .start(&SessionId("selected".into()), "selected-web")
            .unwrap();
        preview.answer(
            start.request,
            Ok(PanelReply::PreviewServer(ServerReply::NeedsReview)),
        );
        assert_eq!(preview.server.needs_review.as_deref(), Some("selected-web"));
        let review = preview.review("selected-web").unwrap();
        preview.answer(
            review.request,
            Ok(PanelReply::PreviewReview(navak_ipc::PreviewReviewReply {
                id: "card".into(),
                revision: 0,
            })),
        );
        assert!(matches!(
            preview.review.as_ref().map(|r| &r.state),
            Some(ReviewState::Held)
        ));
        let new_start = preview
            .start(&SessionId("selected".into()), "selected-web")
            .unwrap();
        preview.follow(Some(SessionId("another".into())));
        preview.answer(
            new_start.request,
            Ok(PanelReply::PreviewServer(ServerReply::Running {
                port: 4444,
                restart: None,
            })),
        );
        assert_eq!(preview.server.state, None);
        let status = preview.server_status().unwrap();
        preview.hide();
        preview.answer(
            status.request,
            Ok(PanelReply::PreviewServer(ServerReply::Starting)),
        );
        assert_eq!(preview.server.state, None);
        assert!(preview.poll_active(Instant::now()).is_none());
    }

    #[test]
    fn stop_is_available_while_start_waits_and_its_late_answer_cannot_restore_running() {
        let mut preview = selected();
        let session = SessionId("selected".into());
        let status = preview.server_status().unwrap();
        preview.answer(
            status.request,
            Ok(PanelReply::PreviewServer(ServerReply::Stopped)),
        );
        let start = preview.start(&session, "selected-web").unwrap();
        let stop = preview.stop(&session).unwrap();
        assert!(preview.stop(&session).is_none());
        preview.answer(
            stop.request,
            Ok(PanelReply::PreviewServer(ServerReply::Stopped)),
        );
        preview.answer(
            start.request,
            Ok(PanelReply::PreviewServer(ServerReply::Running {
                port: 3200,
                restart: None,
            })),
        );
        assert_eq!(preview.server.state, Some(ServerReply::Stopped));
    }

    #[test]
    fn review_still_works_against_an_engine_without_server_controls() {
        let mut preview = selected();
        let status = preview.server_status().unwrap();
        preview.answer(
            status.request,
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::Unsupported,
                message: String::new(),
            }),
        );
        assert!(
            preview
                .start(&SessionId("selected".into()), "selected-web")
                .is_none()
        );
        assert!(preview.review("selected-web").is_some());
    }

    #[test]
    fn retries_keep_the_same_review_and_a_late_reply_cannot_mark_another_project() {
        let mut preview = Preview::default();
        preview.follow(Some(SessionId("one".into())));
        let read = preview.read().unwrap();
        preview.answer(
            read.request,
            Ok(PanelReply::PreviewConfig(Box::new(Reply::Found {
                source: PreviewSource::NavakToml,
                entries: vec![PreviewEntry::Server {
                    name: "Web".into(),
                    port: 3000,
                    selection: Some("picked".into()),
                }],
                truncated: false,
            }))),
        );
        assert!(preview.review("missing").is_none());
        let first = preview.review("picked").unwrap();
        assert!(preview.review("picked").is_none());
        preview.answer(first.request, Err(ActionError::Unavailable));
        let retry = preview.review("picked").unwrap();
        assert_eq!(first.op, retry.op);
        preview.follow(Some(SessionId("two".into())));
        preview.answer(
            retry.request,
            Ok(PanelReply::PreviewReview(navak_ipc::PreviewReviewReply {
                id: "first-card".into(),
                revision: 0,
            })),
        );
        assert!(preview.review.is_none());
    }
    #[test]
    fn switching_session_or_tab_drops_old_names_and_pending_reads() {
        let mut preview = Preview::default();
        let answer = || Ok(PanelReply::PreviewConfig(Box::new(Reply::Missing)));
        assert!(preview.read().is_none());
        let first = SessionId("a".into());
        let second = SessionId("b".into());
        assert!(preview.follow(Some(first.clone())));
        let a = preview.read().unwrap();
        assert_eq!(a.op, PanelOp::PreviewConfig(first));
        assert!(preview.follow(Some(second.clone())));
        let b = preview.read().unwrap();
        assert_eq!(b.op, PanelOp::PreviewConfig(second));
        preview.answer(a.request, answer());
        assert!(matches!(preview.state,State::Loading(id) if id == b.request));
        preview.hide();
        preview.answer(b.request, answer());
        assert!(matches!(preview.state, State::Idle));
        let reopen = preview.read().unwrap();
        preview.answer(b.request, answer());
        assert!(matches!(preview.state,State::Loading(id) if id == reopen.request));
        preview.answer(reopen.request, answer());
        assert!(matches!(preview.state, State::Ready(_)));
        preview.follow(None);
        assert!(matches!(preview.state, State::Idle));
        assert!(preview.read().is_none());
    }
}
