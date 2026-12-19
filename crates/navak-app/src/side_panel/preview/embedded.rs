//! Geometry and IPC for a page explicitly opened by the owner.
mod navigation;
mod picker;
mod recording;
mod tabs;
use std::sync::Mutex;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::{Placement, Selectable as _, WindowExt as _};
use gpui_kit::{Bounds, Pixels, Window, canvas};
use navak_ipc::{PreviewViewRequest as Request, PreviewViewport};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::*;
use crate::side_panel::view::SidePanelView;

static NEXT_VIEW: Mutex<u64> = Mutex::new(1);

#[derive(Default)]
pub(super) struct Embedded {
    active: Option<Active>,
    failure: Option<Failure>,
    last_view_id: Option<u64>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Failure {
    Geometry,
    Host,
    Open,
    Layout,
    Action(PageAction),
    Unsupported,
    Blocked(navak_ipc::PreviewBlock),
}
struct Active {
    id: u64,
    session: SessionId,
    port: u16,
    run_id: Option<String>,
    #[cfg(windows)]
    host: Option<navak_win::preview_host::PreviewHost>,
    hwnd: Option<u64>,
    desired: Option<[i32; 4]>,
    exposure: Exposure,
    activation_cover: bool,
    applied: Option<PageLayout>,
    open: Option<RequestId>,
    layout: Option<(RequestId, PageLayout)>,
    action: Option<PendingAction>,
    nav: navigation::Navigation,
    tabs: tabs::Tabs,
    picker: picker::Picker<picker::Recipient>,
    recording: recording::Recorder,
    preset: PreviewViewport,
    reloads: u64,
    ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PageLayout {
    rect: [i32; 4],
    visible: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Exposure {
    Clear,
    Covered,
    /// A previously shown helper must acknowledge hide before the engine rechecks its lease on show.
    Resuming,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageAction {
    Reload,
    Viewport(PreviewViewport),
}

struct PendingAction {
    action: PageAction,
    // A layout acknowledgement may be outstanding when a button is pressed.
    request: Option<RequestId>,
}

fn ask(next: &mut u64, op: Request) -> PanelRequest {
    *next += 1;
    PanelRequest {
        request: RequestId(PREVIEW_REQUESTS + *next),
        op: PanelOp::PreviewView(op),
    }
}

impl Active {
    /// Only show an acknowledged client size. Moving the host in the GPUI window
    /// or pinging the same size leaves its already-confirmed contents visible.
    fn may_show(&self, rect: [i32; 4]) -> bool {
        let shown = PageLayout {
            rect,
            visible: true,
        };
        self.ready
            && self.exposure == Exposure::Clear
            && self.applied == Some(shown)
            && self.layout.is_none_or(|(_, in_flight)| in_flight == shown)
    }

    #[cfg(windows)]
    fn place(&mut self, parent: isize, rect: [i32; 4]) -> Option<(u64, [i32; 4])> {
        let local = [0, 0, rect[2], rect[3]];
        let show = self.may_show(local);
        if self.host.is_none() {
            self.host = Some(navak_win::preview_host::PreviewHost::new(parent).ok()?);
        }
        let host = self.host.as_mut()?;
        host.place(parent, rect, show).ok()?;
        Some((host.handle(), local))
    }

    fn update(&mut self, next: &mut u64) -> Option<PanelRequest> {
        let rect = self.desired?;
        if !self.may_show(rect) {
            self.picker.cancel();
            self.recording.cancel();
        }
        if self.recording.cancelling() {
            return self.recording.next(next);
        }
        if !self.ready {
            if self.open.is_some() || self.exposure == Exposure::Covered {
                return None;
            }
            let request = ask(
                next,
                Request::Open {
                    view_id: self.id,
                    session_id: self.session.clone(),
                    parent_hwnd: self.hwnd?,
                    rect,
                },
            );
            self.open = Some(request.request);
            return Some(request);
        }
        if self.layout.is_some()
            || self.recording.in_flight()
            || self.picker.waiting()
            || self.nav.waiting()
            || self.tabs.waiting()
            || self.action.as_ref().is_some_and(|a| a.request.is_some())
        {
            return None;
        }
        if let Some(pick) = self.picker.next(next) {
            return Some(pick);
        }
        if self.exposure == Exposure::Resuming && self.applied.is_none_or(|old| !old.visible) {
            self.exposure = Exposure::Clear;
        }
        let target = PageLayout {
            rect,
            visible: self.exposure == Exposure::Clear,
        };
        if self.applied != Some(target) {
            return Some(self.queue_layout(next, target));
        }
        if !target.visible {
            return None;
        }
        if let Some(req) = self.recording.next(next) {
            return Some(req);
        }
        let Some(pending) = self.action.as_mut() else {
            return self
                .tabs
                .next(self.id, next)
                .or_else(|| self.nav.next(self.id, next));
        };
        let view_id = self.id;
        let op = match pending.action {
            PageAction::Reload => Request::Reload { view_id },
            PageAction::Viewport(preset) => Request::Viewport { view_id, preset },
        };
        let request = ask(next, op);
        pending.request = Some(request.request);
        Some(request)
    }
    fn queue_layout(&mut self, next: &mut u64, layout: PageLayout) -> PanelRequest {
        let request = ask(
            next,
            Request::Layout {
                view_id: self.id,
                rect: layout.rect,
                visible: layout.visible,
            },
        );
        self.layout = Some((request.request, layout));
        request
    }
}

impl Preview {
    pub(in crate::side_panel) fn running_port(&self) -> Option<u16> {
        match self.server.state.as_ref() {
            Some(ServerReply::Running { port, .. })
                if self.server.error.is_none() && !self.server.busy() =>
            {
                Some(*port)
            }
            _ => None,
        }
    }

    pub(in crate::side_panel) fn view_session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }
    pub(in crate::side_panel) fn view_active(&self) -> bool {
        self.embedded.active.is_some()
    }
    fn palette_page(&self, id: u64) -> Option<&Active> {
        self.embedded.active.as_ref().filter(|a| {
            a.id == id
                && self.session.as_ref() == Some(&a.session)
                && Some(a.port) == self.running_port()
                && a.run_id.as_deref() == self.server.run_id()
                && a.desired.is_some_and(|rect| a.may_show(rect))
        })
    }
    /// A fixed stage name for the offscreen probe. It carries no page or IPC data.
    pub(in crate::side_panel) fn page_stage(&self) -> &'static str {
        if let Some(failure) = self.embedded.failure {
            return match failure {
                Failure::Geometry => "geometry_failed",
                Failure::Host => "host_failed",
                Failure::Open => "open_failed",
                Failure::Layout => "layout_failed",
                Failure::Action(PageAction::Reload) => "reload_failed",
                Failure::Action(PageAction::Viewport(_)) => "viewport_failed",
                Failure::Unsupported => "unsupported",
                Failure::Blocked(navak_ipc::PreviewBlock::DebugPort) => "blocked_debug_port",
                Failure::Blocked(navak_ipc::PreviewBlock::Profile) => "blocked_profile",
                Failure::Blocked(navak_ipc::PreviewBlock::Policy) => "blocked_policy",
            };
        }
        match &self.embedded.active {
            None if self.embedded.last_view_id.is_some() => "closed",
            None => "idle",
            Some(a) if a.exposure == Exposure::Covered => "covered",
            Some(a) if a.open.is_some() => "opening",
            Some(a) if !a.ready => "measuring",
            Some(a) if !a.desired.is_some_and(|r| a.may_show(r)) => "layout",
            Some(_) => "acknowledged",
        }
    }
    pub(in crate::side_panel) fn page_preset(&self) -> Option<PreviewViewport> {
        self.embedded
            .active
            .as_ref()
            .filter(|a| a.applied.is_some())
            .map(|a| a.preset)
    }
    pub(in crate::side_panel) fn page_reloads(&self) -> u64 {
        self.embedded.active.as_ref().map_or(0, |a| a.reloads)
    }
    pub(in crate::side_panel) fn page_visible(&self) -> bool {
        #[cfg(windows)]
        {
            self.embedded
                .active
                .as_ref()
                .and_then(|a| a.host.as_ref())
                .is_some_and(|host| host.window_visible())
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
    pub(in crate::side_panel) fn view_owns(&self, request: RequestId) -> bool {
        self.embedded.active.as_ref().is_some_and(|a| {
            a.open == Some(request)
                || a.recording.owns(request)
                || a.nav.owns(request)
                || a.tabs.owns(request)
                || a.layout.is_some_and(|(r, _)| r == request)
                || a.action
                    .as_ref()
                    .is_some_and(|p| p.request == Some(request))
        })
    }
    fn begin_view(&mut self, session: &SessionId) {
        let Some(port) = self.running_port() else {
            return;
        };
        if self.session.as_ref() != Some(session) || self.view_active() {
            return;
        }
        let id = {
            let mut next = NEXT_VIEW.lock().unwrap_or_else(|e| e.into_inner());
            let Some(after) = next.checked_add(1) else {
                return;
            };
            std::mem::replace(&mut *next, after)
        };
        self.embedded.failure = None;
        self.embedded.last_view_id = Some(id);
        self.embedded.active = Some(Active {
            id,
            session: session.clone(),
            port,
            run_id: self.server.run_id().map(str::to_owned),
            #[cfg(windows)]
            host: None,
            hwnd: None,
            desired: None,
            exposure: Exposure::Clear,
            activation_cover: false,
            applied: None,
            open: None,
            layout: None,
            action: None,
            nav: navigation::Navigation::default(),
            tabs: tabs::Tabs::default(),
            picker: Default::default(),
            recording: Default::default(),
            preset: PreviewViewport::default(),
            reloads: 0,
            ready: false,
        });
    }
    fn page_action(
        &mut self,
        session: &SessionId,
        id: u64,
        action: PageAction,
    ) -> Option<PanelRequest> {
        let port = self.running_port()?;
        if self.session.as_ref() != Some(session) {
            return None;
        }
        let a = self.embedded.active.as_mut()?;
        if a.id != id
            || a.exposure != Exposure::Clear
            || a.port != port
            || a.run_id.as_deref() != self.server.run_id()
            || a.applied.is_none()
            || a.action.is_some()
            || a.nav.busy()
            || a.tabs.busy()
            || action == PageAction::Viewport(a.preset)
        {
            return None;
        }
        a.picker.cancel();
        if action == PageAction::Reload {
            a.recording.cancel();
        }
        a.action = Some(PendingAction {
            action,
            request: None,
        });
        a.update(&mut self.next)
    }
    fn cover_view(&mut self) -> Option<PanelRequest> {
        let a = self.embedded.active.as_mut()?;
        a.picker.cancel();
        a.exposure = Exposure::Covered;
        #[cfg(windows)]
        if let Some(host) = &mut a.host
            && host.hide().is_err()
        {
            return self.fail_view(Failure::Host);
        }
        a.update(&mut self.next)
    }
    pub(in crate::side_panel) fn close_view(&mut self) -> Option<PanelRequest> {
        self.embedded.failure = None;
        let a = self.embedded.active.take()?;
        (a.ready || a.open.is_some()).then(|| ask(&mut self.next, Request::Close { view_id: a.id }))
    }
    pub(in crate::side_panel) fn check_view_server(&mut self) -> Option<PanelRequest> {
        if self.embedded.active.as_ref().is_some_and(|a| {
            self.session.as_ref() != Some(&a.session)
                || Some(a.port) != self.running_port()
                || a.run_id.as_deref() != self.server.run_id()
        }) {
            self.close_view()
        } else {
            None
        }
    }
    fn place_host(
        &mut self,
        id: u64,
        parent: Option<isize>,
        rect: Option<[i32; 4]>,
    ) -> Option<PanelRequest> {
        self.embedded.active.as_ref().filter(|a| a.id == id)?;
        if let Some(close) = self.check_view_server() {
            return Some(close);
        }
        let active = self.embedded.active.as_mut()?;
        let Some(rect) = rect else {
            return self.fail_view(Failure::Geometry);
        };
        #[cfg(windows)]
        let area = parent.and_then(|parent| active.place(parent, rect));
        #[cfg(not(windows))]
        let area = {
            let _ = (active, parent, rect);
            None
        };
        self.measure(id, area)
    }

    fn fail_view(&mut self, failure: Failure) -> Option<PanelRequest> {
        let close = self.close_view();
        self.embedded.failure = Some(failure);
        close
    }

    fn measure(&mut self, id: u64, area: Option<(u64, [i32; 4])>) -> Option<PanelRequest> {
        let a = self.embedded.active.as_mut().filter(|a| a.id == id)?;
        let Some((hwnd, rect)) = area.filter(|(h, _)| a.hwnd.is_none_or(|old| old == *h)) else {
            return self.fail_view(Failure::Host);
        };
        a.hwnd = Some(hwnd);
        a.desired = Some(rect);
        if a.exposure == Exposure::Covered && !a.activation_cover {
            a.exposure = Exposure::Resuming;
        }
        a.update(&mut self.next)
    }
    pub(in crate::side_panel) fn view_answer(
        &mut self,
        request: RequestId,
        result: Result<PanelReply, ActionError>,
    ) -> Option<PanelRequest> {
        if !self.view_owns(request) {
            return None;
        }
        let active = self.embedded.active.as_mut()?;
        if active.recording.owns(request) {
            active.recording.answer(request, result);
            return active.update(&mut self.next);
        }
        if active.tabs.owns(request) {
            let before = active.tabs.current();
            active.tabs.answer(result, &mut active.nav);
            if active.tabs.current() != before {
                active.recording.cancel();
            }
            return active.update(&mut self.next);
        }
        if active.nav.owns(request) {
            if !active.nav.answer(result) {
                return self.fail_view(Failure::Layout);
            }
            active.tabs.remember(active.nav.address());
            // Tab-bound controls need the helper's active tab as soon as the page opens.
            if active.nav.address().is_some() && active.desired.is_some_and(|r| active.may_show(r))
            {
                active.tabs.queue_read();
            }
            return active.update(&mut self.next);
        }
        let action = active
            .action
            .as_ref()
            .filter(|pending| pending.request == Some(request))
            .map(|pending| pending.action);
        if !matches!(result, Ok(PanelReply::Done)) {
            let failure = if let Ok(PanelReply::PreviewBlocked(reason)) = result {
                Failure::Blocked(reason)
            } else if action.is_none()
                && matches!(
                    result,
                    Ok(PanelReply::TailRefused {
                        refusal: TailRefusal::Unsupported,
                        ..
                    })
                )
            {
                Failure::Unsupported
            } else if let Some(action) = action {
                Failure::Action(action)
            } else if active.ready {
                Failure::Layout
            } else {
                Failure::Open
            };
            return self.fail_view(failure);
        }
        if let Some(action) = action {
            active.action = None;
            match action {
                PageAction::Viewport(preset) => active.preset = preset,
                PageAction::Reload => active.reloads = active.reloads.saturating_add(1),
            }
        } else if active.open == Some(request) {
            active.open = None;
            active.ready = true;
        } else if let Some((_, layout)) = active.layout.take() {
            active.applied = Some(layout);
        }
        active.update(&mut self.next)
    }
    /// A silent helper crash also becomes visible when the rectangle stays still.
    pub(in crate::side_panel) fn ping_view(&mut self) -> Option<PanelRequest> {
        let a = self.embedded.active.as_mut()?;
        if !a.ready
            || a.exposure != Exposure::Clear
            || a.layout.is_some()
            || a.action.is_some()
            || a.nav.waiting()
            || a.tabs.waiting()
            || a.recording.in_flight()
        {
            return None;
        }
        let rect = a.desired?;
        if a.may_show(rect) && a.recording.check() {
            return a.update(&mut self.next);
        }
        Some(a.queue_layout(
            &mut self.next,
            PageLayout {
                rect,
                visible: true,
            },
        ))
    }

    fn toolbar(
        &self,
        editable: bool,
        session: &SessionId,
        s: &PreviewStrings,
        view: &Entity<SidePanelView>,
    ) -> Option<AnyElement> {
        let active = self
            .embedded
            .active
            .as_ref()
            .filter(|a| a.applied.is_some())?;
        let id = active.id;
        let controls = [
            (PageAction::Reload, "reload", AssetIcon::RotateCw, s.reload),
            (
                PageAction::Viewport(PreviewViewport::Responsive),
                "responsive",
                AssetIcon::MoveHorizontal,
                s.responsive,
            ),
            (
                PageAction::Viewport(PreviewViewport::Phone),
                "phone",
                AssetIcon::Smartphone,
                s.phone,
            ),
            (
                PageAction::Viewport(PreviewViewport::Tablet),
                "tablet",
                AssetIcon::Tablet,
                s.tablet,
            ),
        ];
        let buttons = controls.map(|(action, name, icon, label)| {
            let view = view.clone();
            let session = session.clone();
            let mut context = gpui_kit::KeyContext::default();
            context.add("BrowserRuntimeControl");
            context.set("control", name);
            let mut button = Button::new(name)
                .small()
                .ghost()
                .tab_stop(true)
                .key_context(context)
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
                .tooltip_placement(Placement::Top)
                .disabled(active.action.is_some() || active.nav.busy() || active.tabs.busy());
            if let PageAction::Viewport(preset) = action {
                let selected = active.preset == preset;
                button = button.selected(selected).toggled(selected);
            }
            button.on_click(move |_, _, cx| {
                view.update(cx, |panel, cx| {
                    if panel.host.shown() == Some(crate::side_panel::Tab::Browser)
                        && panel.compat.read(cx).model().has_webview_runtime()
                    {
                        let request = panel.preview.page_action(&session, id, action);
                        panel.emit_all(request, cx);
                        cx.notify();
                    }
                })
            })
        });
        let selected = active.picker.live();
        let label = if selected { s.cancel_pick } else { s.pick };
        let target = view.clone();
        let pick = Button::new("preview-pick-element")
            .small()
            .ghost()
            .tab_stop(true)
            .key_context("BrowserRuntimeControl control=pick")
            .icon(AssetIcon::SquareDashedMousePointer)
            .selected(selected)
            .toggled(selected)
            .accessibility_label(label)
            .tooltip(label)
            .tooltip_placement(Placement::Top)
            .disabled(
                !selected && (!editable || active.picker.busy() || self.pick_page(id).is_none()),
            )
            .on_click(move |_, window, cx| {
                target.update(cx, |panel, cx| panel.toggle_preview_pick(id, window, cx))
            });
        Some(
            h_flex()
                .flex_none()
                .gap(px_rems(2))
                .children(buttons)
                .child(pick)
                .into_any_element(),
        )
    }

    pub(in crate::side_panel) fn page_region(
        &self,
        installed: bool,
        editable: bool,
        s: &'static PreviewStrings,
        t: &NavakTokens,
        view: Entity<SidePanelView>,
        window: &Window,
    ) -> Option<AnyElement> {
        let port = self.running_port()?;
        let session = self.session.clone()?;
        let active = self.embedded.active.as_ref();
        let title = match self.embedded.failure {
            Some(Failure::Unsupported) => s.page_unsupported.into(),
            Some(Failure::Action(PageAction::Reload)) => s.reload_failed.into(),
            Some(Failure::Action(PageAction::Viewport(_))) => s.viewport_failed.into(),
            Some(Failure::Blocked(reason)) => match reason {
                navak_ipc::PreviewBlock::Policy => s.page_policy,
                navak_ipc::PreviewBlock::DebugPort => s.page_debug_port,
                navak_ipc::PreviewBlock::Profile => s.page_profile,
            }
            .into(),
            Some(_) => s.page_failed.into(),
            None if active.is_some_and(|a| !a.ready || a.applied.is_none()) => {
                s.opening_page.into()
            }
            None => match active.and_then(|a| a.action.as_ref()) {
                Some(pending) => match pending.action {
                    PageAction::Reload => s.reloading.into(),
                    PageAction::Viewport(_) => s.resizing.into(),
                },
                None => format!("{} · :{port}", s.page),
            },
        };
        let label = if active.is_some() {
            s.close_page
        } else {
            s.open_page
        };
        let button_view = view.clone();
        let id = active.map(|a| a.id);
        let toolbar = if installed {
            self.toolbar(editable, &session, s, &view)
        } else {
            None
        };
        let button = Button::new("preview-page-toggle")
            .small()
            .ghost()
            .tab_stop(true)
            .key_context("BrowserRuntimeControl control=page")
            .icon(if id.is_some() {
                IconName::Close
            } else {
                IconName::Globe
            })
            .accessibility_label(label)
            .tooltip(label)
            .tooltip_placement(Placement::Top)
            .disabled(!installed || self.embedded.failure == Some(Failure::Unsupported))
            .on_click(move |_, _, cx| {
                button_view.update(cx, |panel, cx| {
                    if panel.preview.view_session() != Some(&session)
                        || panel.host.shown() != Some(crate::side_panel::Tab::Browser)
                    {
                        return;
                    }
                    if let Some(id) = id {
                        if panel
                            .preview
                            .embedded
                            .active
                            .as_ref()
                            .is_some_and(|a| a.id == id)
                        {
                            panel.close_page(cx);
                        }
                    } else if panel.compat.read(cx).model().has_webview_runtime() {
                        panel.preview.begin_view(&session);
                        cx.notify();
                    }
                })
            });
        let mut region = v_flex()
            .w_full()
            .flex_none()
            .px(px_rems(12))
            .py(px_rems(4))
            .child(
                h_flex()
                    .items_center()
                    .gap(px_rems(4))
                    .child(
                        div()
                            .id("preview-page-state")
                            .role(Role::Status)
                            .flex_1()
                            .min_w_0()
                            .text_role(t.font.body)
                            .text_color(t.text.secondary)
                            .child(title),
                    )
                    .children(toolbar)
                    .children(
                        active
                            .filter(|a| a.applied.is_some() && !a.recording.show_details())
                            .map(|a| self.recording_row(a, s, t, &view)),
                    )
                    .child(button),
            );
        if let Some(id) = id {
            region = region.children(
                active
                    .filter(|a| a.applied.is_some() && a.recording.show_details())
                    .map(|a| self.recording_row(a, s, t, &view)),
            );
            region = region.children(active.and_then(|a| a.tab_strip(s, t, &view)));
            region = region.children(active.and_then(|a| a.navigation_row(s, t, &view)));
            // Preserve room for the server controls below. A tablet can use most of the
            // panel width at a normal window height, instead of shrinking to a thumbnail.
            let height = (f32::from(window.viewport_size().height) - 390.).clamp(64., 460.);
            // This sibling sits outside the scrolling list. Only its inner content may be
            // occupied by a HWND; the header, button and surrounding controls stay in GPUI.
            let measure = canvas(
                move |bounds, window, cx| {
                    let clipped = bounds
                        .intersect(&window.content_mask().bounds)
                        .intersect(&window.fully_visible_bounds());
                    let rect = physical_rect(clipped, window.scale_factor());
                    let hwnd = match HasWindowHandle::window_handle(window)
                        .map(|handle| handle.as_raw())
                    {
                        Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
                        _ => None,
                    };
                    let overlay = SidePanelView::preview_covered(&view, window, cx);
                    // Hide the desktop-owned ancestor before GPUI paints the overlay,
                    // even if an earlier helper command has yet to return.
                    view.update(cx, |panel, cx| {
                        if !panel
                            .preview
                            .embedded
                            .active
                            .as_ref()
                            .is_some_and(|a| a.id == id)
                        {
                            return;
                        }
                        if overlay {
                            panel.cover_preview_page(cx);
                            return;
                        }
                        let request = panel.preview.place_host(id, hwnd, rect);
                        #[cfg(windows)]
                        panel.watch_preview_palette(id, window, cx);
                        if request.is_some() || !panel.preview.view_active() {
                            panel.emit_all(request, cx);
                            cx.notify();
                        }
                    });
                },
                |_, (), _, _| {},
            )
            .size_full();
            region = region.child(
                div()
                    .id("preview-page-viewport")
                    .role(Role::Region)
                    .aria_label(s.page)
                    .h(px(height))
                    .w_full()
                    .overflow_hidden()
                    .border_1()
                    .border_color(t.border.hairline)
                    .child(measure),
            );
        }
        Some(region.into_any_element())
    }
}

impl SidePanelView {
    /// The numeric view and fixed stage for the offscreen palette probe.
    pub(crate) fn preview_stage_for_probe(&self) -> (Option<u64>, &'static str) {
        (
            self.preview.embedded.last_view_id,
            self.preview.page_stage(),
        )
    }

    pub(crate) fn preview_activation_changed(
        &mut self,
        active: bool,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let Some(page) = self.preview.embedded.active.as_mut() else {
            return;
        };
        if active {
            if std::mem::take(&mut page.activation_cover) {
                cx.notify();
            }
        } else if page.picker.busy() {
            page.activation_cover = true;
            self.cover_preview_page(cx);
        }
    }
    pub(crate) fn cover_preview_page(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if self
            .preview
            .embedded
            .active
            .as_ref()
            .is_some_and(|a| a.exposure != Exposure::Covered)
        {
            let ask = self.preview.cover_view();
            self.emit_all(ask, cx);
            cx.notify();
        }
    }

    fn preview_covered(view: &Entity<Self>, window: &mut Window, cx: &mut gpui_kit::App) -> bool {
        view.read(cx)
            .preview
            .embedded
            .active
            .as_ref()
            .is_some_and(|a| a.activation_cover)
            || (window.root::<gpui_kit::base::Root>().flatten().is_some()
                && (window.has_active_dialog(cx) || window.has_active_sheet(cx)))
            || view.read(cx).preview_window.as_ref().is_some_and(|root| {
                root.upgrade()
                    .is_none_or(|root| root.read(cx).preview_overlay_open(cx))
            })
    }

    #[cfg(windows)]
    fn watch_preview_palette(
        &mut self,
        id: u64,
        window: &Window,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let Some(host) = self
            .preview
            .embedded
            .active
            .as_mut()
            .and_then(|a| a.host.as_mut())
        else {
            return;
        };
        let mut requests = match host.palette_requests() {
            Ok(Some(requests)) => requests,
            Ok(None) => return,
            Err(_) => {
                tracing::warn!("preview palette notification unavailable");
                return;
            }
        };
        cx.spawn_in(window, async move |panel, cx| {
            while requests.recv().await.is_some() {
                if cx
                    .update(|window, cx| {
                        let Some(panel) = panel.upgrade() else { return };
                        if Self::preview_covered(&panel, window, cx) {
                            return;
                        }
                        let panel = panel.read(cx);
                        if panel.host.shown() != Some(crate::side_panel::Tab::Browser)
                            || !panel
                                .preview
                                .palette_page(id)
                                .and_then(|a| a.host.as_ref())
                                .is_some_and(|host| host.take_palette_focus())
                        {
                            return;
                        }
                        // Escape should return to the Browser panel while the page is revealed.
                        let focus = panel.focus_handle.clone();
                        window.focus(&focus, cx);
                        focus.dispatch_action(&crate::commands::OpenPalette, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
}

fn physical_rect(bounds: Bounds<Pixels>, scale: f32) -> Option<[i32; 4]> {
    let x = (f32::from(bounds.origin.x) * scale).ceil() as i32;
    let y = (f32::from(bounds.origin.y) * scale).ceil() as i32;
    let corner = bounds.bottom_right();
    let w = ((f32::from(corner.x) * scale).floor() as i32).checked_sub(x)?;
    let h = ((f32::from(corner.y) * scale).floor() as i32).checked_sub(y)?;
    (w > 0 && h > 0 && w <= 65_535 && h <= 65_535).then_some([x, y, w, h])
}

#[cfg(test)]
mod tests {
    use super::*;
    fn running() -> Preview {
        let mut p = Preview::default();
        p.follow(Some(SessionId("chosen".into())));
        p.server.state = Some(ServerReply::Running {
            port: 3000,
            restart: None,
        });
        p
    }
    fn begin(p: &mut Preview) -> u64 {
        let session = p.session.clone().unwrap();
        p.begin_view(&session);
        p.embedded.active.as_ref().unwrap().id
    }
    fn req(p: PanelRequest) -> Request {
        let PanelOp::PreviewView(r) = p.op else {
            panic!("expected preview.view")
        };
        r
    }
    fn acknowledge_view(p: &mut Preview, id: u64) {
        let open = p.measure(id, Some((42, [0, 0, 70, 60]))).unwrap();
        let layout = p.view_answer(open.request, Ok(PanelReply::Done)).unwrap();
        assert!(
            p.view_answer(layout.request, Ok(PanelReply::Done))
                .is_none()
        );
    }

    #[test]
    fn deactivated_picker_stays_covered_until_a_fresh_show_is_acknowledged() {
        let mut p = running();
        let id = begin(&mut p);
        acknowledge_view(&mut p, id);
        p.embedded.active.as_mut().unwrap().activation_cover = true;
        let hide = p.cover_view().unwrap();
        assert!(p.view_answer(hide.request, Ok(PanelReply::Done)).is_none());
        let rect = [0, 0, 70, 60];
        assert!(p.measure(id, Some((42, rect))).is_none());
        assert!(!p.embedded.active.as_ref().unwrap().may_show(rect));
        p.embedded.active.as_mut().unwrap().activation_cover = false;
        let show = p.measure(id, Some((42, rect))).unwrap();
        assert!(!p.embedded.active.as_ref().unwrap().may_show(rect));
        assert!(p.view_answer(show.request, Ok(PanelReply::Done)).is_none());
        assert!(p.embedded.active.as_ref().unwrap().may_show(rect));
    }

    #[test]
    fn address_entry_waits_for_a_read_and_a_reopened_view_ignores_its_reply() {
        use navak_ipc::{PreviewNavigateAction, PreviewNavigation};
        let mut p = running();
        let id = begin(&mut p);
        acknowledge_view(&mut p, id);
        let read = p.poll_location().unwrap();
        let location = || {
            Ok(PanelReply::PreviewNavigation(PreviewNavigation {
                address: Some("/start".into()),
                can_back: false,
                can_forward: false,
                rejected: false,
            }))
        };
        let initial_tabs = p.view_answer(read.request, location()).unwrap();
        assert!(matches!(initial_tabs.op, PanelOp::PreviewTabs(_)));
        assert!(p.poll_location().is_none());
        let state = navak_ipc::PreviewTabs {
            active: 1,
            items: vec![1],
            rejected: false,
        };
        assert!(
            p.view_answer(initial_tabs.request, Ok(PanelReply::PreviewTabs(state)))
                .is_none()
        );
        let refresh = p.poll_location().unwrap();
        let visit = PreviewNavigateAction::Visit {
            address: "/chapter".into(),
        };
        assert!(p.navigate(id, visit.clone()).is_none());
        let move_page = p.view_answer(refresh.request, location()).unwrap();
        assert!(
            matches!(move_page.op, PanelOp::PreviewNavigate(ref request) if request.view_id == id && request.action == visit)
        );
        p.close_view().unwrap();
        let other = begin(&mut p);
        acknowledge_view(&mut p, other);
        assert!(p.view_answer(move_page.request, location()).is_none());
        assert!(!p.navigation_status().0);
    }

    #[test]
    fn palette_requires_the_current_acknowledged_page_and_run() {
        let mut p = running();
        let id = begin(&mut p);
        assert!(p.palette_page(id).is_none());
        acknowledge_view(&mut p, id);
        assert!(p.palette_page(id).is_some());
        p.measure(id, Some((42, [0, 0, 60, 45])));
        assert!(p.palette_page(id).is_none());
        p.close_view();
        let next = begin(&mut p);
        acknowledge_view(&mut p, next);
        assert!(p.palette_page(id).is_none());
        p.server.state = Some(ServerReply::Running {
            port: 3000,
            restart: Some(PreviewRestartTarget {
                run_id: "replacement".into(),
                selection: "web".into(),
            }),
        });
        assert!(p.palette_page(next).is_none());
    }

    #[test]
    fn an_overlay_preserves_the_view_and_waits_for_a_verified_show_after_a_late_reply() {
        let mut p = running();
        let id = begin(&mut p);
        acknowledge_view(&mut p, id);
        let read = p.poll_location().unwrap();
        assert!(p.cover_view().is_none());
        assert_eq!(p.page_stage(), "covered");
        assert!(p.palette_page(id).is_none());
        assert!(p.poll_location().is_none());
        assert!(p.ping_view().is_none());
        // Dismiss before the read has answered and resize under the overlay.
        let rect = [0, 0, 100, 54];
        assert!(p.measure(id, Some((42, rect))).is_none());
        let hide = p
            .view_answer(
                read.request,
                Ok(PanelReply::PreviewNavigation(
                    navak_ipc::PreviewNavigation {
                        address: Some("/draft".into()),
                        can_back: true,
                        can_forward: false,
                        rejected: false,
                    },
                )),
            )
            .unwrap();
        let ticket = hide.request;
        assert!(
            matches!(req(hide), Request::Layout { view_id, visible: false, .. } if view_id == id)
        );
        let show = p.view_answer(ticket, Ok(PanelReply::Done)).unwrap();
        let ticket = show.request;
        assert!(
            matches!(req(show), Request::Layout { view_id, visible: true, rect: r } if view_id == id && r == rect)
        );
        assert!(p.palette_page(id).is_none());
        assert!(p.view_answer(ticket, Ok(PanelReply::Done)).is_none());
        assert_eq!(p.palette_page(id).unwrap().nav.address(), Some("/draft"));
        assert!(p.navigation_status().1);
    }

    #[test]
    fn an_outstanding_tab_reply_updates_the_covered_view_without_revealing_it() {
        let mut p = running();
        let id = begin(&mut p);
        acknowledge_view(&mut p, id);
        let location = p.poll_location().unwrap();
        let navigation = navak_ipc::PreviewNavigation {
            address: Some("/form".into()),
            can_back: false,
            can_forward: false,
            rejected: false,
        };
        let tabs = p
            .view_answer(
                location.request,
                Ok(PanelReply::PreviewNavigation(navigation)),
            )
            .unwrap();
        assert!(matches!(tabs.op, PanelOp::PreviewTabs(_)));
        assert!(p.cover_view().is_none());
        let reply = navak_ipc::PreviewTabs {
            active: 2,
            items: vec![1, 2],
            rejected: false,
        };
        let hide = p
            .view_answer(tabs.request, Ok(PanelReply::PreviewTabs(reply)))
            .unwrap();
        assert!(p.view_answer(hide.request, Ok(PanelReply::Done)).is_none());
        assert_eq!(p.tab_position(), (2, 2));
        assert_eq!(p.page_stage(), "covered");
        let show = p.measure(id, Some((42, [0, 0, 70, 60]))).unwrap();
        assert!(p.view_answer(show.request, Ok(PanelReply::Done)).is_none());
        assert_eq!(p.palette_page(id).unwrap().nav.address(), Some("/form"));
        assert_eq!(p.tab_position(), (2, 2));
    }

    #[test]
    fn covering_during_show_never_reveals_the_page_and_a_replaced_run_cannot_resume() {
        let mut p = running();
        let id = begin(&mut p);
        let rect = [0, 0, 75, 60];
        let open = p.measure(id, Some((42, rect))).unwrap();
        let show = p.view_answer(open.request, Ok(PanelReply::Done)).unwrap();
        assert!(p.cover_view().is_none());
        let hide = p.view_answer(show.request, Ok(PanelReply::Done)).unwrap();
        assert!(p.palette_page(id).is_none());
        let ticket = hide.request;
        assert!(matches!(req(hide), Request::Layout { visible: false, .. }));
        assert!(p.view_answer(ticket, Ok(PanelReply::Done)).is_none());
        p.server.state = Some(ServerReply::Running {
            port: 3000,
            restart: Some(PreviewRestartTarget {
                run_id: "replacement".into(),
                selection: "web".into(),
            }),
        });
        let close = p.place_host(id, None, Some(rect)).unwrap();
        assert!(matches!(req(close), Request::Close { view_id } if view_id == id));
        assert_eq!(p.page_stage(), "closed");
    }

    #[test]
    fn page_actions_wait_for_layout_and_only_report_acknowledged_changes() {
        let mut p = running();
        let session = p.session.clone().unwrap();
        let id = begin(&mut p);
        let phone = PageAction::Viewport(PreviewViewport::Phone);
        assert!(p.page_action(&session, id, phone).is_none());
        assert_eq!(p.page_preset(), None);
        acknowledge_view(&mut p, id);
        assert!(
            p.page_action(&SessionId("other".into()), id, phone)
                .is_none()
        );
        assert!(p.page_action(&session, id + 1, phone).is_none());
        let ping = p.ping_view().unwrap();
        assert!(p.page_action(&session, id, phone).is_none());
        assert!(p.page_action(&session, id, PageAction::Reload).is_none());
        let resize = p.view_answer(ping.request, Ok(PanelReply::Done)).unwrap();
        let ticket = resize.request;
        assert!(
            matches!(req(resize), Request::Viewport { view_id, preset: PreviewViewport::Phone } if view_id == id)
        );
        assert_eq!(p.page_preset(), Some(PreviewViewport::Responsive));
        assert!(p.ping_view().is_none());
        let rect = [0, 0, 80, 65];
        assert!(p.measure(id, Some((42, rect))).is_none());
        let layout = p.view_answer(ticket, Ok(PanelReply::Done)).unwrap();
        assert_eq!(p.page_preset(), Some(PreviewViewport::Phone));
        let ticket = layout.request;
        assert!(matches!(req(layout), Request::Layout { rect: r, .. } if r == rect));
        assert!(p.view_answer(ticket, Ok(PanelReply::Done)).is_none());
        assert!(p.page_action(&session, id, phone).is_none());
        let reload = p.page_action(&session, id, PageAction::Reload).unwrap();
        let ticket = reload.request;
        assert!(matches!(req(reload), Request::Reload { view_id } if view_id == id));
        assert_eq!(p.page_reloads(), 0);
        assert!(p.view_answer(ticket, Ok(PanelReply::Done)).is_none());
        assert_eq!(p.page_reloads(), 1);
        assert_eq!(p.page_preset(), Some(PreviewViewport::Phone));
    }

    #[test]
    fn failed_and_retired_view_actions_cannot_change_a_reopened_page() {
        let mut p = running();
        let session = p.session.clone().unwrap();
        let tablet = PageAction::Viewport(PreviewViewport::Tablet);
        let id = begin(&mut p);
        acknowledge_view(&mut p, id);
        let pending = p.page_action(&session, id, tablet).unwrap();
        assert!(p.close_view().is_some());
        let replacement = begin(&mut p);
        acknowledge_view(&mut p, replacement);
        assert!(
            p.view_answer(pending.request, Ok(PanelReply::Done))
                .is_none()
        );
        assert!(p.page_action(&session, id, tablet).is_none());
        assert_eq!(p.page_preset(), Some(PreviewViewport::Responsive));
        let pending = p.page_action(&session, replacement, tablet).unwrap();
        assert!(
            p.view_answer(pending.request, Err(ActionError::Failed))
                .is_some()
        );
        assert_eq!(p.page_stage(), "viewport_failed");
        assert_eq!(p.page_preset(), None);
        let id = begin(&mut p);
        acknowledge_view(&mut p, id);
        let reload = p.page_action(&session, id, PageAction::Reload).unwrap();
        assert!(
            p.view_answer(
                reload.request,
                Ok(PanelReply::PreviewBlocked(navak_ipc::PreviewBlock::Policy))
            )
            .is_some()
        );
        assert_eq!(p.page_stage(), "blocked_policy");
        assert_eq!(p.page_reloads(), 0);
    }

    #[test]
    fn a_replacement_server_on_the_same_port_requires_a_new_page_open() {
        let mut p = running();
        let session = p.session.clone().unwrap();
        let running = |run_id: &str| ServerReply::Running {
            port: 3000,
            restart: Some(PreviewRestartTarget {
                run_id: run_id.into(),
                selection: "web".into(),
            }),
        };
        p.server.state = Some(running("first"));
        let id = begin(&mut p);
        acknowledge_view(&mut p, id);
        p.server.state = Some(running("second"));
        assert!(p.page_action(&session, id, PageAction::Reload).is_none());
        assert!(
            matches!(req(p.check_view_server().unwrap()), Request::Close {view_id} if view_id == id)
        );
        assert_eq!(p.page_stage(), "closed");
        assert_eq!(p.page_preset(), None);
    }
    #[test]
    fn open_stays_hidden_until_ready_and_layout_coalesces_to_latest_rect() {
        let mut p = running();
        assert!(!p.view_active());
        assert_eq!(p.page_stage(), "idle");
        let id = begin(&mut p);
        assert_eq!(p.page_stage(), "measuring");
        let a = [0, 0, 70, 60];
        let b = [0, 0, 71, 60];
        let c = [0, 0, 60, 52];
        let open = p.measure(id, Some((42, a))).unwrap();
        assert_eq!(p.page_stage(), "opening");
        let ticket = open.request;
        assert!(
            matches!(req(open),Request::Open{view_id,parent_hwnd:42,rect,..} if view_id==id && rect==a)
        );
        assert!(p.measure(id, Some((42, b))).is_none());
        let show = p.view_answer(ticket, Ok(PanelReply::Done)).unwrap();
        assert_eq!(p.page_stage(), "layout");
        assert!(!p.embedded.active.as_ref().unwrap().may_show(b));
        let pending = show.request;
        assert!(matches!(req(show),Request::Layout{rect,visible:true,..} if rect==b));
        assert!(p.measure(id, Some((42, a))).is_none());
        assert!(p.measure(id, Some((42, c))).is_none());
        assert!(p.ping_view().is_none());
        let latest = p.view_answer(pending, Ok(PanelReply::Done)).unwrap();
        assert!(!p.embedded.active.as_ref().unwrap().may_show(b));
        assert!(!p.embedded.active.as_ref().unwrap().may_show(c));
        let pending = latest.request;
        assert!(matches!(req(latest),Request::Layout{rect,..} if rect==c));
        assert!(p.view_answer(pending, Ok(PanelReply::Done)).is_none());
        assert_eq!(p.page_stage(), "acknowledged");
        assert!(p.measure(id, Some((42, c))).is_none());
        assert!(p.embedded.active.as_ref().unwrap().may_show(c));
        assert!(p.ping_view().is_some());
        assert!(p.embedded.active.as_ref().unwrap().may_show(c));
        assert!(!p.embedded.active.as_ref().unwrap().may_show(b));
    }
    #[test]
    fn probe_distinguishes_geometry_host_and_rpc_failures() {
        let mut p = running();
        let id = begin(&mut p);
        assert!(p.place_host(id, None, None).is_none());
        assert_eq!(p.page_stage(), "geometry_failed");
        let id = begin(&mut p);
        let rect = [0, 0, 50, 40];
        assert!(p.place_host(id, None, Some(rect)).is_none());
        assert_eq!(p.page_stage(), "host_failed");
        let id = begin(&mut p);
        let open = p.measure(id, Some((42, rect))).unwrap();
        assert!(
            p.view_answer(open.request, Err(ActionError::Failed))
                .is_some()
        );
        assert_eq!(p.page_stage(), "open_failed");
        assert_eq!(p.embedded.last_view_id, Some(id));
        for reason in [
            navak_ipc::PreviewBlock::Policy,
            navak_ipc::PreviewBlock::Profile,
            navak_ipc::PreviewBlock::DebugPort,
        ] {
            let id = begin(&mut p);
            let open = p.measure(id, Some((42, rect))).unwrap();
            assert!(
                p.view_answer(open.request, Ok(PanelReply::PreviewBlocked(reason)))
                    .is_some()
            );
            assert!(p.embedded.failure == Some(Failure::Blocked(reason)));
        }
        let id = begin(&mut p);
        let open = p.measure(id, Some((42, rect))).unwrap();
        let layout = p.view_answer(open.request, Ok(PanelReply::Done)).unwrap();
        assert!(
            p.view_answer(layout.request, Err(ActionError::Failed))
                .is_some()
        );
        assert_eq!(p.page_stage(), "layout_failed");
    }
    #[test]
    fn closing_and_changing_session_discard_late_measurements_and_replies() {
        let mut p = running();
        let old = begin(&mut p);
        let open = p.measure(old, Some((4, [0, 0, 40, 40]))).unwrap().request;
        assert!(matches!(req(p.close_view().unwrap()),Request::Close{view_id} if view_id==old));
        assert_eq!(p.page_stage(), "closed");
        p.follow(Some(SessionId("other".into())));
        p.server.state = Some(ServerReply::Running {
            port: 3000,
            restart: None,
        });
        let new = begin(&mut p);
        assert!(new > old);
        assert!(p.measure(old, Some((4, [1, 1, 10, 10]))).is_none());
        assert!(p.view_answer(open, Ok(PanelReply::Done)).is_none());
        assert!(p.measure(new, Some((4, [0, 0, 15, 15]))).is_some());
        p.server.state = Some(ServerReply::Stopped);
        assert!(
            matches!(req(p.check_view_server().unwrap()),Request::Close{view_id} if view_id==new)
        );
        assert!(!p.view_active());
    }
    #[test]
    fn clipped_fractional_bounds_stay_inside_the_allocated_device_pixels() {
        let bounds = Bounds::new(
            gpui_kit::point(px(6.5), px(8.5)),
            gpui_kit::size(px(100.), px(50.)),
        );
        assert_eq!(physical_rect(bounds, 1.5), Some([10, 13, 149, 74]));
        let clipped = Bounds::new(
            gpui_kit::point(px(10.), px(12.)),
            gpui_kit::size(px(0.2), px(0.3)),
        );
        assert_eq!(physical_rect(clipped, 1.), None);
    }
}
