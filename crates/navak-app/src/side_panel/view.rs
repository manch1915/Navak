//! The right-hand panel as GPUI draws it: the floating card of every panel
//! beside the feed ([`crate::panel_frame`]), its header holding the two tabs,
//! and the active tab's content ([`crate::mcp_panel::view`], [`crate::resources::view`]).
//!
//! The view owns the three models ([`SidePanel`], [`McpPanel`],
//! [`ResourcesPanel`]), turns keys and clicks into their calls and passes
//! what they ask of the engine out as [`PanelCommand`]s; the window hands
//! those to the bridge, never on this thread. While the panel shows, a
//! one-second timer drives the models' [`McpPanel::tick`] and
//! [`ResourcesPanel::tick`] and the countdowns; closed, there is no timer.

use std::time::Duration;

use gpui_kit::{
    AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, UniformListScrollHandle, Window, div,
};
use navak_core::model::SessionId;
use navak_ipc::Event;

use super::strings::PanelStrings;
use super::{Change, KEYS, KeyScope, PANEL_CONTEXT, PanelKey, SidePanel, Tab};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::mcp_panel::{McpPanel, ServerAction};
use crate::panel_frame as frame;
use crate::requests_view::RequestsView;
use crate::resources::{Group, ResourcesPanel};
use crate::sidebar::{Sidebar, WINDOW_CONTEXT};
use crate::switches_view::SwitchesView;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};

gpui_kit::actions!(
    side_panel,
    [
        /// Opens the right-hand panel on its last tab, or closes it.
        TogglePanel,
        /// Shows the MCP servers, or closes the panel when they show.
        ShowMcpPanel,
        /// Shows the resources, or closes the panel when they show.
        ShowResourcesPanel,
        /// Opens the embedded browser panel.
        ShowBrowserPanel,
        /// Selects an element of the current local preview for the front draft.
        PickPreviewElement,
        /// The next row of the panel.
        PanelNext,
        /// The previous row.
        PanelPrevious,
        /// Opens the row: a server's journal, a group's processes.
        PanelOpenRow,
        /// Closes the row.
        PanelCollapseRow,
        /// Opens or closes the row.
        PanelToggleRow,
        /// Restarts the highlighted MCP server.
        PanelRestart,
        /// Stops the highlighted MCP server.
        PanelStop,
        /// Releases the highlighted MCP server's lease.
        PanelRelease,
        /// Reads the list of MCP servers that can be imported.
        PanelPreviewImport,
        /// Shows account connections in the MCP panel.
        PanelConnections,
        /// Puts the highlighted session to sleep.
        PanelSleep,
        /// Kills the highlighted session, after a confirmation.
        PanelKill,
        /// The next order of the resources.
        PanelSort,
        /// Closes the panel and gives focus back.
        PanelClose,
        /// The other button of the kill confirmation.
        ConfirmSwitch,
        /// Chooses the focused button of the kill confirmation.
        ConfirmChoose,
        /// Cancels the kill.
        ConfirmCancel,
    ]
);

/// The key context of the kill confirmation.
pub const CONFIRM_CONTEXT: &str = "KillConfirm";

/// The card's width in a wide window.
pub const PANEL_WIDTH_PX: u16 = 400;
/// The card's width in a narrow one.
pub const PANEL_NARROW_PX: u16 = 360;

/// How often the open panel looks at its timers.
const TICK: Duration = Duration::from_secs(1);

/// Registers the panel's keys, from [`KEYS`], and the confirmation's.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
    // Let the native tab list move focus and activate its tab before a
    // panel row or session shortcut gets the same keystroke.
    cx.bind_keys(
        ["left", "right", "home", "end", "enter", "space"]
            .map(|key| KeyBinding::new(key, gpui_kit::NoAction, Some("SidePanelTabs"))),
    );
    cx.bind_keys(
        ["up", "down", "pageup", "pagedown", "home", "end"]
            .map(|key| KeyBinding::new(key, gpui_kit::NoAction, Some("PreviewConfigList"))),
    );
    cx.bind_keys(
        ["enter", "space"]
            .map(|key| KeyBinding::new(key, gpui_kit::NoAction, Some("BrowserRuntimeControl"))),
    );
}

/// The bindings.
pub fn bindings() -> Vec<KeyBinding> {
    let mut bindings: Vec<KeyBinding> = KEYS
        .iter()
        .map(|entry| {
            let context = Some(match entry.scope {
                KeyScope::Window => WINDOW_CONTEXT,
                KeyScope::Panel => PANEL_CONTEXT,
            });
            match entry.action {
                PanelKey::Toggle => KeyBinding::new(entry.keys, TogglePanel, context),
                PanelKey::Show(Tab::Mcp) => KeyBinding::new(entry.keys, ShowMcpPanel, context),
                PanelKey::Show(Tab::Resources) => {
                    KeyBinding::new(entry.keys, ShowResourcesPanel, context)
                }
                PanelKey::Show(Tab::Browser) => {
                    KeyBinding::new(entry.keys, ShowBrowserPanel, context)
                }
                PanelKey::Next => KeyBinding::new(entry.keys, PanelNext, context),
                PanelKey::Previous => KeyBinding::new(entry.keys, PanelPrevious, context),
                PanelKey::Open => KeyBinding::new(entry.keys, PanelOpenRow, context),
                PanelKey::Collapse => KeyBinding::new(entry.keys, PanelCollapseRow, context),
                PanelKey::Expand => KeyBinding::new(entry.keys, PanelToggleRow, context),
                PanelKey::Restart => KeyBinding::new(entry.keys, PanelRestart, context),
                PanelKey::Stop => KeyBinding::new(entry.keys, PanelStop, context),
                PanelKey::Release => KeyBinding::new(entry.keys, PanelRelease, context),
                PanelKey::PreviewImport => KeyBinding::new(entry.keys, PanelPreviewImport, context),
                PanelKey::Connections => KeyBinding::new(entry.keys, PanelConnections, context),
                PanelKey::Sleep => KeyBinding::new(entry.keys, PanelSleep, context),
                PanelKey::Kill => KeyBinding::new(entry.keys, PanelKill, context),
                PanelKey::Sort => KeyBinding::new(entry.keys, PanelSort, context),
                PanelKey::Close => KeyBinding::new(entry.keys, PanelClose, context),
            }
        })
        .collect();
    let confirm = Some(CONFIRM_CONTEXT);
    for keys in ["tab", "shift-tab", "left", "right"] {
        bindings.push(KeyBinding::new(keys, ConfirmSwitch, confirm));
    }
    for keys in ["enter", "space"] {
        bindings.push(KeyBinding::new(keys, ConfirmChoose, confirm));
    }
    bindings.push(KeyBinding::new("escape", ConfirmCancel, confirm));
    bindings.push(KeyBinding::new("escape", PanelClose, Some("McpImport")));
    bindings.push(KeyBinding::new("escape", PanelClose, Some("McpConnectors")));
    bindings.push(KeyBinding::new("escape", PanelClose, Some("BrowserPanel")));
    bindings.push(KeyBinding::new(
        "ctrl-shift-s",
        PickPreviewElement,
        Some("BrowserPanel"),
    ));
    bindings
}

/// The panel's window-wide keys on `element`, the window's root: they work
/// wherever focus is.
pub fn window_keys(panel: &Entity<SidePanelView>, element: Div) -> Div {
    let toggle = panel.clone();
    let mcp = panel.clone();
    let resources = panel.clone();
    let browser = panel.clone();
    element
        .on_action(move |_: &TogglePanel, window, cx| {
            toggle.update(cx, |this, cx| this.toggle(window, cx));
        })
        .on_action(move |_: &ShowMcpPanel, window, cx| {
            mcp.update(cx, |this, cx| this.press_tab(Tab::Mcp, window, cx));
        })
        .on_action(move |_: &ShowResourcesPanel, window, cx| {
            resources.update(cx, |this, cx| this.press_tab(Tab::Resources, window, cx));
        })
        .on_action(move |_: &ShowBrowserPanel, window, cx| {
            browser.update(cx, |this, cx| this.show(Tab::Browser, window, cx));
        })
}

/// A call for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct PanelCommand(pub PanelRequest);

impl EventEmitter<PanelCommand> for SidePanelView {}

/// The panel. See the module documentation.
pub struct SidePanelView {
    pub(crate) strings: &'static Strings,
    pub(crate) host: SidePanel,
    pub(crate) mcp: McpPanel,
    /// Window where the owner asked to sign in. A background reply may update the
    /// drawer, but only this window may bring up the system browser while active.
    pub(crate) login_window: Option<gpui_kit::AnyWindowHandle>,
    pub(crate) resources: ResourcesPanel,
    pub(crate) focus_handle: FocusHandle,
    /// The kill confirmation's buttons take focus here.
    pub(crate) confirm_focus: FocusHandle,
    /// The kill button holds the confirmation's focus; the cancel button
    /// holds it first.
    pub(crate) confirm_on_kill: bool,
    /// Where focus goes back when the panel closes.
    return_focus: Option<FocusHandle>,
    pub(crate) sidebar: Entity<Sidebar>,
    pub(crate) requests: Entity<RequestsView>,
    pub(crate) switches: Entity<SwitchesView>,
    pub(crate) mcp_scroll: UniformListScrollHandle,
    pub(crate) resources_scroll: UniformListScrollHandle,
    ticker: Option<Task<()>>,
    pub(super) compat: Entity<crate::compat::view::CompatView>,
    runtime_watch: Option<gpui_kit::Subscription>,
    pub(crate) preview_window: Option<gpui_kit::WeakEntity<crate::window::MainWindow>>,
    pub(super) preview: super::preview::Preview,
    preview_scroll: gpui_kit::ScrollHandle,
    probe: Option<super::probe::PanelProbe>,
    /// Redraws the profile line when the followed switches change.
    _switches_watch: gpui_kit::Subscription,
    /// The overview cards' own reads (the diff).
    pub(crate) cards: super::cards::CardsModel,
    /// What the overview reads from elsewhere.
    pub(crate) cards_host: super::cards::view::CardsHost,
    /// The MCP form's fields, made when a form first opens.
    pub(crate) mcp_inputs: Option<crate::mcp_panel::form_view::McpInputs>,
}

impl SidePanelView {
    /// A closed panel; `sidebar`, `requests` and `switches` name sessions,
    /// tell which wait for an answer and which MCP profile the open one has.
    pub fn new(
        strings: &'static Strings,
        sidebar: Entity<Sidebar>,
        requests: Entity<RequestsView>,
        switches: Entity<SwitchesView>,
        compat: Entity<crate::compat::view::CompatView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let switches_watch = Self::watch(&switches, cx);
        Self {
            strings,
            host: SidePanel::new(),
            mcp: McpPanel::new(),
            login_window: None,
            resources: ResourcesPanel::new(),
            focus_handle: cx.focus_handle(),
            confirm_focus: cx.focus_handle(),
            confirm_on_kill: false,
            return_focus: None,
            sidebar,
            requests,
            switches,
            mcp_scroll: UniformListScrollHandle::new(),
            resources_scroll: UniformListScrollHandle::new(),
            ticker: None,
            compat,
            runtime_watch: None,
            preview_window: None,
            preview: Default::default(),
            preview_scroll: Default::default(),
            probe: None,
            _switches_watch: switches_watch,
            cards: super::cards::CardsModel::new(),
            cards_host: super::cards::view::CardsHost::default(),
            mcp_inputs: None,
        }
    }

    /// The profile line follows the switches.
    fn watch(switches: &Entity<SwitchesView>, cx: &mut Context<Self>) -> gpui_kit::Subscription {
        cx.observe(switches, |this, switches, cx| {
            if this.preview.view_active() && switches.read(cx).model().menu().is_some() {
                this.cover_preview_page(cx);
            }
            if this.host.shown() == Some(Tab::Mcp) {
                cx.notify();
            }
        })
    }

    /// Follows the pane in front of a split window: its card's requests
    /// and its switches, whose changes redraw the profile line from now on.
    pub fn follow_pane(
        &mut self,
        requests: Entity<RequestsView>,
        switches: Entity<SwitchesView>,
        cx: &mut Context<Self>,
    ) {
        if self.switches != switches {
            self._switches_watch = Self::watch(&switches, cx);
            self.switches = switches;
        }
        self.requests = requests;
        cx.notify();
    }

    /// Arms the check (`--panel-act=…`): it starts once the MCP list was read.
    pub fn arm(&mut self, probe: Option<super::probe::PanelProbe>) {
        self.probe = probe;
    }

    /// The host's model.
    pub fn host(&self) -> &SidePanel {
        &self.host
    }

    /// The MCP panel's model.
    pub fn mcp(&self) -> &McpPanel {
        &self.mcp
    }

    /// The resource panel's model.
    pub fn resources(&self) -> &ResourcesPanel {
        &self.resources
    }

    /// Whether the panel or its confirmation holds focus.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    pub(super) fn emit_all(
        &mut self,
        asks: impl IntoIterator<Item = PanelRequest>,
        cx: &mut Context<Self>,
    ) {
        for ask in asks {
            cx.emit(PanelCommand(ask));
        }
    }

    pub(super) fn start_preview(
        &mut self,
        displayed_session: &SessionId,
        selection: &str,
        cx: &mut Context<Self>,
    ) {
        let ask = self.preview.start(displayed_session, selection);
        self.emit_all(ask, cx);
        cx.notify();
    }

    pub(super) fn stop_preview(&mut self, displayed_session: &SessionId, cx: &mut Context<Self>) {
        let ask = self.preview.stop(displayed_session);
        if ask.is_some() {
            self.close_page(cx);
        }
        self.emit_all(ask, cx);
        cx.notify();
    }

    pub(super) fn restart_preview(
        &mut self,
        session: &SessionId,
        target: &navak_ipc::PreviewRestartTarget,
        cx: &mut Context<Self>,
    ) {
        if self.host.shown() == Some(Tab::Browser)
            && let Some(ask) = self.preview.restart(session, target)
        {
            self.close_page(cx);
            self.emit_all([ask], cx);
            cx.notify();
        }
    }

    pub(super) fn review_preview(&mut self, selection: &str, cx: &mut Context<Self>) {
        let ask = self.preview.review(selection);
        self.emit_all(ask, cx);
        cx.notify();
    }

    pub(super) fn show_preview_outbox(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(links) = &self.cards_host.links {
            links
                .outbox
                .update(cx, |outbox, cx| outbox.show(window, cx));
        }
    }

    /// Whether an answer is this panel's.
    pub fn owns(request: RequestId) -> bool {
        McpPanel::owns(request)
            || ResourcesPanel::owns(request)
            || super::cards::CardsModel::owns(request)
            || super::preview::Preview::owns(request)
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        let now = now_ms();
        if McpPanel::owns(request) {
            let asks = self.mcp.on_answer(request, outcome, now);
            let still_active = self
                .login_window
                .is_some_and(|window| Some(window) == cx.active_window());
            if let Some(address) = self.mcp.requested_login_address(still_active) {
                cx.open_url(address);
            }
            self.emit_all(asks, cx);
        } else if ResourcesPanel::owns(request) {
            self.resources.on_answer(request, outcome, now);
            let ask = self.resources.refresh(now);
            self.emit_all(ask, cx);
        } else if self.owns_preview_pick(request) {
            // A failed local dispatch has no window to receive a selection.
            let _ = self.preview_pick_answer(request, outcome, cx);
        } else if self.preview.view_owns(request) {
            let ask = self.preview.view_answer(request, outcome);
            self.emit_all(ask, cx);
        } else if super::preview::Preview::owns(request) {
            self.preview.answer(request, outcome);
            let ask = self.preview.check_view_server();
            self.emit_all(ask, cx);
        } else if super::cards::CardsModel::owns(request) {
            let asks = self.cards.on_answer(request, outcome, now);
            self.emit_cards(asks, cx);
        }
        cx.notify();
    }

    /// Whether an engine event is for the panel.
    pub fn wants(event: &Event) -> bool {
        McpPanel::wants(event) || matches!(event, Event::ResourcesUpdate(_))
    }

    /// An event [`Self::wants`].
    pub fn on_event(&mut self, event: &Event, cx: &mut Context<Self>) {
        if let Event::ResourcesUpdate(snapshot) = event {
            self.resources.on_update((**snapshot).clone(), now_ms());
            cx.notify();
            return;
        }
        let asks = self.mcp.on_any_event(event);
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// Tracks the focused pane, including when the Browser tab is closed.
    pub(crate) fn follow_preview(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        if self.preview.view_session() != session.as_ref() {
            self.close_page(cx);
        }
        if self.preview.follow(session) && self.host.shown() == Some(Tab::Browser) {
            self.refresh_preview(cx);
        }
    }

    pub(super) fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        self.close_page(cx);
        self.preview_scroll.set_offset(Default::default());
        let config = self.preview.read();
        let status = self.preview.server_status();
        self.emit_all(config.into_iter().chain(status), cx);
        cx.notify();
    }

    pub(crate) fn close_page(&mut self, cx: &mut Context<Self>) {
        let active = self.preview.view_active();
        let ask = self.preview.close_view();
        self.emit_all(ask, cx);
        if active {
            cx.notify();
        }
    }

    pub(crate) fn preview_page_active(&self) -> bool {
        self.preview.view_active()
    }

    pub(in crate::side_panel) fn page_visible(&self) -> bool {
        self.preview.page_visible()
    }

    pub(crate) fn preview_disconnected(&mut self, cx: &mut Context<Self>) {
        // The lost pipe owns its helper. Drop old-generation callbacks locally.
        let _ = self.preview.close_view();
        self.preview.hide();
        cx.notify();
    }

    /// The link to the engine is up, the first time or again.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        if self.host.shown() == Some(Tab::Browser) {
            self.refresh_preview(cx);
        }
        let asks = self.mcp.on_connected();
        self.emit_all(asks, cx);
        // A subscription went with the old connection.
        self.resources.link_restored();
        let ask = self.resources.subscribe();
        self.emit_all(ask, cx);
        let asks = self.cards.on_connected(now_ms());
        self.emit_cards(asks, cx);
        cx.notify();
    }

    /// Opens on the last tab, or closes.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let change = self.host.toggle();
        self.changed(change, window, cx);
    }

    /// The key of `tab`.
    pub fn press_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let change = self.host.press_tab(tab);
        self.changed(change, window, cx);
    }

    /// Shows `tab` (a click on it).
    pub fn show(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let change = self.host.show(tab);
        self.changed(change, window, cx);
    }

    /// Closes the panel.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let change = self.host.close();
        self.changed(change, window, cx);
    }

    fn changed(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let now = now_ms();
        match change {
            Change::None => {}
            Change::Opened(tab) => {
                self.reveal(tab, now, cx);
                if tab == Tab::Mcp {
                    self.mcp_sample_form(window, cx);
                }
                if !self.focus_handle.contains_focused(window, cx) {
                    self.return_focus = window.focused(cx);
                }
                window.focus(&self.focus_handle, cx);
            }
            Change::Switched { from, to } => {
                self.conceal(from, cx);
                self.reveal(to, now, cx);
                window.focus(&self.focus_handle, cx);
            }
            Change::Closed(tab) => {
                self.conceal(tab, cx);
                // Dropping the task stops the timer.
                self.ticker = None;
                let back = self.return_focus.take();
                if self.focus_handle.contains_focused(window, cx)
                    && let Some(back) = back
                {
                    window.focus(&back, cx);
                }
            }
        }
        cx.notify();
    }

    fn reveal(&mut self, tab: Tab, now: i64, cx: &mut Context<Self>) {
        if self.ticker.is_none() {
            let this = cx.entity().downgrade();
            self.ticker = Some(cx.spawn(async move |_, cx| {
                loop {
                    cx.background_executor().timer(TICK).await;
                    let ticked = this.update(cx, |this, cx| this.tick(cx));
                    if ticked.is_err() {
                        break;
                    }
                }
            }));
        }
        match tab {
            Tab::Browser => {
                self.refresh_preview(cx);
                self.runtime_watch = Some(cx.observe(&self.compat, |panel, compat, cx| {
                    if panel.preview.view_active() && !compat.read(cx).model().has_webview_runtime()
                    {
                        panel.close_page(cx);
                    }
                    cx.notify();
                }));
                self.compat.update(cx, |view, cx| view.check_runtime(cx));
            }
            Tab::Mcp => {
                let asks = self.mcp.show(now);
                self.emit_all(asks, cx);
            }
            Tab::Resources => {
                let ask = self.resources.show(now);
                self.emit_all(ask, cx);
                let ask = self.resources.subscribe();
                self.emit_all(ask, cx);
            }
        }
    }

    fn conceal(&mut self, tab: Tab, cx: &mut Context<Self>) {
        match tab {
            Tab::Browser => {
                self.runtime_watch = None;
                self.close_page(cx);
                self.preview.hide();
            }
            Tab::Mcp => {
                self.mcp.hide();
                self.confirm_on_kill = false;
            }
            Tab::Resources => {
                let ask = self.resources.unsubscribe();
                self.emit_all(ask, cx);
                self.resources.hide();
                self.confirm_on_kill = false;
            }
        }
    }

    /// One second passed while the panel shows.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let now = now_ms();
        match self.host.shown() {
            Some(Tab::Mcp) => {
                let ask = self.mcp.tick(now);
                self.emit_all(ask, cx);
                let ask = self.mcp.poll_connector(now);
                self.emit_all(ask, cx);
            }
            Some(Tab::Resources) => {
                let ask = self.resources.tick(now);
                self.emit_all(ask, cx);
            }
            Some(Tab::Browser) => {
                let ask = self.preview.poll_active(std::time::Instant::now());
                if self.preview.pick_busy() {
                    let pick = self.preview.poll_pick();
                    self.emit_all(pick, cx);
                    self.emit_all(ask, cx);
                    return;
                }
                let location = self.preview.poll_location();
                if ask.is_some() && location.is_none() {
                    let ping = self.preview.ping_view();
                    self.emit_all(ping, cx);
                }
                self.emit_all(location, cx);
                self.emit_all(ask, cx);
                return;
            }
            None => return,
        }
        // Countdowns and "running for N s" move on.
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        match self.host.shown() {
            Some(Tab::Mcp) => {
                self.mcp.step(forward);
                if let Some(index) = self.mcp.selected_index() {
                    self.mcp_scroll
                        .scroll_to_item(index, gpui_kit::ScrollStrategy::Center);
                }
            }
            Some(Tab::Resources) => {
                self.resources.step(forward);
                if let Some(line) = self.resources.selected_line() {
                    self.resources_scroll
                        .scroll_to_item(line, gpui_kit::ScrollStrategy::Center);
                }
            }
            Some(Tab::Browser) | None => {}
        }
        cx.notify();
    }

    /// Opens (`Some(true)`), closes (`Some(false)`) or toggles the row.
    pub(crate) fn expand(&mut self, open: Option<bool>, cx: &mut Context<Self>) {
        match self.host.shown() {
            Some(Tab::Mcp) => {
                let is_open =
                    self.mcp.expanded().is_some() && self.mcp.expanded() == self.mcp.selected();
                if open.is_none_or(|want| want != is_open) {
                    let ask = self.mcp.toggle_expanded();
                    self.emit_all(ask, cx);
                }
            }
            Some(Tab::Resources) => self.resources.toggle_expanded(open),
            Some(Tab::Browser) | None => {}
        }
        cx.notify();
    }

    /// Does `action` to the highlighted server (its key).
    pub(crate) fn act_on_server(
        &mut self,
        action: ServerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.mcp.selected().cloned() else {
            return;
        };
        self.press_server(&server, action, window, cx);
    }

    /// Does `action` to `server`, the one its button was drawn for. One
    /// with calls under way asks to confirm first; the cancel button takes
    /// focus.
    pub(crate) fn press_server(
        &mut self,
        server: &navak_core::mcp::ServerName,
        action: ServerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.shown() != Some(Tab::Mcp) {
            return;
        }
        let ask = self.mcp.press(server, action, now_ms());
        self.emit_all(ask, cx);
        if self.mcp.confirming().is_some() {
            self.confirm_on_kill = false;
            window.focus(&self.confirm_focus, cx);
        }
        cx.notify();
    }

    fn selected_session(&self) -> Option<SessionId> {
        match self.resources.selected() {
            Some(Group::Session(id)) => Some(id.clone()),
            _ => None,
        }
    }

    /// Puts the highlighted session to sleep (its key).
    pub(crate) fn sleep_selected(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.selected_session() else {
            return;
        };
        self.press_sleep(&session, cx);
    }

    /// Puts `session`, the one its button was drawn for, to sleep.
    pub(crate) fn press_sleep(&mut self, session: &SessionId, cx: &mut Context<Self>) {
        if self.host.shown() != Some(Tab::Resources) {
            return;
        }
        let ask = self.resources.press_sleep(session);
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// Asks to confirm ending the highlighted process, or killing the
    /// highlighted session; the cancel button takes focus.
    pub(crate) fn kill_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.shown() == Some(Tab::Resources) && self.resources.selected_process().is_some()
        {
            if self.resources.ask_kill_process() {
                self.confirm_on_kill = false;
                window.focus(&self.confirm_focus, cx);
            }
            cx.notify();
            return;
        }
        let Some(session) = self.selected_session() else {
            return;
        };
        self.press_kill(&session, window, cx);
    }

    /// Asks to confirm ending process `pid` of `session`, the one its
    /// button was drawn for.
    pub(crate) fn press_kill_process(
        &mut self,
        session: &SessionId,
        pid: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.shown() != Some(Tab::Resources) {
            return;
        }
        if self.resources.press_kill_process(session, pid) {
            self.confirm_on_kill = false;
            window.focus(&self.confirm_focus, cx);
        }
        cx.notify();
    }

    /// Highlights a process (a click on its line).
    pub(crate) fn select_process(&mut self, group: &Group, pid: u32, cx: &mut Context<Self>) {
        self.resources.select_process(group, pid);
        cx.notify();
    }

    /// Asks to confirm killing `session`, the one its button was drawn for.
    pub(crate) fn press_kill(
        &mut self,
        session: &SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.shown() != Some(Tab::Resources) {
            return;
        }
        if self.resources.press_kill(session) {
            self.confirm_on_kill = false;
            window.focus(&self.confirm_focus, cx);
        }
        cx.notify();
    }

    /// The confirmation's chosen button: `kill` is the action's own (kill,
    /// or the stop or restart of a busy server), else cancel.
    pub(crate) fn confirm_choose(
        &mut self,
        kill: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (self.host.shown(), kill) {
            (Some(Tab::Mcp), true) => {
                let ask = self.mcp.confirm_act(now_ms());
                self.emit_all(ask, cx);
            }
            (Some(Tab::Mcp), false) => self.mcp.cancel_act(),
            (_, true) => {
                let ask = self.resources.confirm_kill();
                self.emit_all(ask, cx);
            }
            (_, false) => self.resources.cancel_kill(),
        }
        self.confirm_on_kill = false;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Highlights a server (a click).
    pub(crate) fn select_server(
        &mut self,
        server: &navak_core::mcp::ServerName,
        cx: &mut Context<Self>,
    ) {
        self.mcp.select(server);
        cx.notify();
    }

    /// Highlights a group (a click).
    pub(crate) fn select_group(&mut self, group: &Group, cx: &mut Context<Self>) {
        self.resources.select(group);
        cx.notify();
    }

    /// The next order of the resources.
    pub(crate) fn sort(&mut self, cx: &mut Context<Self>) {
        if self.host.shown() == Some(Tab::Resources) {
            self.resources.cycle_sort();
            cx.notify();
        }
    }
}

impl Focusable for SidePanelView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The words for an action that did not go.
pub fn reason(s: &PanelStrings, error: ActionError) -> &'static str {
    match error {
        ActionError::Busy => s.reason_busy,
        ActionError::NotFound => s.reason_not_found,
        ActionError::Rejected
        | ActionError::TooLarge
        | ActionError::IdTaken
        | ActionError::PickUnsupported
        | ActionError::PickExpired => s.reason_rejected,
        ActionError::Unavailable => s.reason_unavailable,
        ActionError::Unknown | ActionError::Lost => s.reason_unknown,
        ActionError::Failed => s.reason_failed,
    }
}

/// Bytes as people read them: `418 MB`, `1.2 GB`, `640 KB`.
pub fn bytes(s: &PanelStrings, value: u64) -> String {
    const KB: f64 = 1024.0;
    let value = value as f64;
    if value >= KB * KB * KB {
        format!("{:.1} {}", value / (KB * KB * KB), s.units[2])
    } else if value >= KB * KB {
        format!("{:.0} {}", value / (KB * KB), s.units[1])
    } else {
        format!("{:.0} {}", value / KB, s.units[0])
    }
}

/// "MCP 6/6" for the status bar; nothing before the list was read. A
/// failing server turns it to the attention colour, and the words say it.
pub fn mcp_status(
    strings: &Strings,
    tokens: &NavakTokens,
    panel: &SidePanelView,
) -> impl IntoElement {
    let item = div();
    let Some((ok, total)) = panel.mcp.summary() else {
        return item;
    };
    let text = strings
        .panels
        .mcp_status_bar
        .replace("{ok}", &ok.to_string())
        .replace("{n}", &total.to_string());
    item.text_color(if server_down(ok, total) {
        tokens.attention.text
    } else {
        tokens.text.tertiary
    })
    .child(text)
}

/// Whether the status bar's MCP count asks for a look: a server failed or
/// waits to restart after a crash. Otherwise it is muted, like the rest of
/// the bar.
fn server_down(healthy: usize, total: usize) -> bool {
    healthy < total
}

impl SidePanelView {
    /// The tabs, the active tab's key when space permits, and the close button.
    fn header(
        &self,
        t: &NavakTokens,
        tab: Tab,
        wide: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let s = &self.strings.panels;
        let tab_button = |id: &'static str, label: &'static str, which: Tab| {
            let view = cx.entity();
            frame::keyboard_tab(t, id, label, tab == which)
                .key_context(match which {
                    Tab::Mcp => "SidePanelTabs header=mcp",
                    Tab::Resources => "SidePanelTabs header=resources",
                    Tab::Browser => "SidePanelTabs header=browser",
                })
                .on_click(move |_, window, cx| {
                    let focus = window.focused(cx);
                    view.update(cx, |this, cx| this.show(which, window, cx));
                    if let Some(focus) = focus {
                        window.focus(&focus, cx);
                    }
                })
        };
        let close = cx.entity();
        let (icon, key): (gpui_kit::component::Icon, Option<&str>) = match tab {
            Tab::Mcp => (
                gpui_kit::component::IconName::Network.into(),
                Some("Ctrl+Alt+M"),
            ),
            Tab::Resources => (gpui_kit::assets::IconName::Cpu.into(), Some("Ctrl+Alt+U")),
            Tab::Browser => (gpui_kit::component::IconName::Globe.into(), None),
        };
        frame::header_bar()
            .child(frame::header_icon(t, icon))
            .child(
                gpui_kit::base::Tabs::new("side-panel-tabs")
                    .flex()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .gap(px_rems(2))
                    .child(tab_button("side-tab-mcp", s.tab_mcp, Tab::Mcp))
                    .child(tab_button(
                        "side-tab-resources",
                        s.tab_resources,
                        Tab::Resources,
                    ))
                    .child(tab_button("side-tab-browser", s.tab_browser, Tab::Browser)),
            )
            .children(key.filter(|_| wide).map(|key| frame::panel_key(t, key)))
            .child(
                frame::close_button(t, "side-close", move |window, cx| {
                    close.update(cx, |this, cx| this.close(window, cx));
                })
                .role(gpui_kit::Role::Button)
                .aria_label(s.close)
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(s.close).build(window, cx)
                }),
            )
    }
}

impl Render for SidePanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.mcp.list_state() != crate::mcp_panel::ListState::Unknown
            && let Some(probe) = &self.probe
        {
            probe.start(cx.entity(), window);
        }
        let Some(tab) = self.host.shown() else {
            // Closed, the panel's place shows the overview.
            return self.render_overview(window, cx);
        };
        let t = *cx.tokens();
        let body: AnyElement = match tab {
            Tab::Mcp => crate::mcp_panel::view::render(self, &t, cx),
            Tab::Resources => crate::resources::view::render(self, &t, window, cx),
            Tab::Browser => {
                let region = self.preview.page_region(
                    self.compat.read(cx).model().has_webview_runtime(),
                    self.preview_window
                        .as_ref()
                        .and_then(|r| r.upgrade())
                        .and_then(|r| r.read(cx).preview_pick_field(window, cx))
                        .is_some_and(|field| {
                            field.read(cx).session() == self.preview.view_session()
                        }),
                    &self.strings.panels.preview,
                    &t,
                    cx.entity(),
                    window,
                );
                let scroller = crate::compat::browser::render(
                    &self.compat,
                    self.preview.render(
                        &self.strings.panels,
                        &t,
                        &self.preview_scroll,
                        cx.entity(),
                    ),
                    &self.preview_scroll,
                    &self.strings.compat,
                    &t,
                    &self.focus_handle,
                    cx,
                );
                gpui_kit::component::v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .children(region)
                    .child(scroller)
                    .into_any_element()
            }
        };
        let focused = self.focus_handle.contains_focused(window, cx);
        let width = frame::card_width(
            f32::from(window.viewport_size().width),
            (PANEL_WIDTH_PX, PANEL_NARROW_PX),
        );
        let (outer, card) = frame::frame(
            &t,
            "side-panel",
            self.strings.panels.label,
            width,
            focused,
            true,
        );
        // With an MCP form open, letters go into its fields, not to the
        // panel's one-letter keys.
        let context = if tab == Tab::Browser {
            "BrowserPanel"
        } else if tab == Tab::Mcp && self.mcp.connectors_open() {
            "McpConnectors"
        } else if tab == Tab::Mcp && self.mcp.form().is_some() {
            crate::mcp_panel::form_view::FORM_CONTEXT
        } else if tab == Tab::Mcp
            && !matches!(
                self.mcp.claude_import(),
                crate::mcp_panel::import::ClaudeImport::Idle
            )
        {
            "McpImport"
        } else {
            PANEL_CONTEXT
        };
        outer
            .tab_group()
            .key_context(context)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &PanelNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &PanelPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &PanelOpenRow, _, cx| this.expand(Some(true), cx)))
            .on_action(
                cx.listener(|this, _: &PanelCollapseRow, _, cx| this.expand(Some(false), cx)),
            )
            .on_action(cx.listener(|this, _: &PanelToggleRow, _, cx| this.expand(None, cx)))
            .on_action(cx.listener(|this, _: &PanelRestart, window, cx| {
                this.act_on_server(ServerAction::Restart, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PanelStop, window, cx| {
                this.act_on_server(ServerAction::Stop, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PanelRelease, window, cx| {
                this.act_on_server(ServerAction::Release, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PanelPreviewImport, window, cx| {
                this.open_mcp_import(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PanelConnections, window, cx| {
                if this.host.shown() == Some(Tab::Mcp) {
                    window.focus(&this.focus_handle, cx);
                    let request = this.mcp.open_connectors();
                    this.emit_all(request, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &PanelSleep, _, cx| this.sleep_selected(cx)))
            .on_action(
                cx.listener(|this, _: &PanelKill, window, cx| this.kill_selected(window, cx)),
            )
            .on_action(cx.listener(|this, _: &PanelSort, _, cx| this.sort(cx)))
            .on_action(cx.listener(|this, _: &PickPreviewElement, window, cx| {
                this.toggle_current_pick(window, cx)
            }))
            .on_action(cx.listener(|this, _: &PanelClose, window, cx| {
                if this.host.shown() == Some(Tab::Browser) && this.cancel_preview_pick(cx) {
                    return;
                }
                if this.host.shown() == Some(Tab::Browser) && this.preview.cancel_address() {
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                } else if this.host.shown() == Some(Tab::Mcp) && this.mcp.connectors_open() {
                    this.mcp.close_connectors();
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                } else if this.host.shown() == Some(Tab::Mcp)
                    && !matches!(
                        this.mcp.claude_import(),
                        crate::mcp_panel::import::ClaudeImport::Idle
                    )
                {
                    this.close_mcp_import(window, cx);
                } else {
                    this.close(window, cx);
                }
            }))
            .child(
                card.child(self.header(&t, tab, width == PANEL_WIDTH_PX, cx))
                    .child(crate::ui::divider(&t))
                    .child(body),
            )
            .into_any_element()
    }
}

/// A short line of muted text.
pub(crate) fn caption(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    div()
        .text_role(t.font.caption)
        .text_color(t.text.tertiary)
        .child(text.into())
}

/// The time now, Unix milliseconds.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[test]
    fn the_mcp_count_is_amber_only_with_a_server_down() {
        assert!(!server_down(6, 6));
        assert!(server_down(4, 6));
    }

    #[test]
    fn sizes_read_in_the_units_people_use() {
        let s = &Language::English.strings().panels;
        assert_eq!(bytes(s, 640 * 1024), "640 KB");
        assert_eq!(bytes(s, 418 * 1024 * 1024), "418 MB");
        assert_eq!(bytes(s, 1288 * 1024 * 1024), "1.3 GB");
    }

    #[test]
    fn every_key_of_the_table_parses() {
        for entry in KEYS {
            assert!(
                gpui_kit::Keystroke::parse(entry.keys).is_ok(),
                "{}",
                entry.keys
            );
        }
        let bindings = bindings();
        let extra = &bindings[KEYS.len()..];
        for (context, count) in [
            (CONFIRM_CONTEXT, 7),
            ("McpImport", 1),
            ("McpConnectors", 1),
            ("BrowserPanel", 2),
        ] {
            assert_eq!(
                extra
                    .iter()
                    .filter(|binding| {
                        binding
                            .predicate()
                            .is_some_and(|p| p.to_string() == context)
                    })
                    .count(),
                count,
                "{context}",
            );
        }
        assert_eq!(extra.len(), 11);
    }
}
