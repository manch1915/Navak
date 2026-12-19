//! The main window: title bar, the session panel, the panes with the feed
//! and the message field of up to four sessions (`crate::split`), and the
//! status bar with the state of the link to the engine.

use std::borrow::Cow;
use std::time::Instant;

mod desktop_card;
mod dictation;

use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::{TitleBar, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, FocusHandle, Focusable as _, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, Subscription, Task, Window, div,
};
use navak_core::model::SessionId;
use navak_ipc::ClientConfig;

use crate::act_probe::ActProbe;
use crate::composer_view::{ComposerView, FocusPreviousRegion};
use crate::engine::{
    ActionError, ActionRequest, Bridge, Command, FeedTicket, LinkState, Options, UnavailableReason,
    Update,
};
use crate::feed_view::{FeedView, FocusFeed, Header};
use crate::i18n::Strings;
use crate::requests_view::{FocusRequest, RequestsView};
use crate::scroll_bench::ScrollBench;
use crate::search_probe::SearchProbe;
use crate::select_probe::SelectProbe;
use crate::session_status::SessionStatus;
use crate::sessions::Grouping;
use crate::sessions::{StateGroup, state_group};
use crate::sidebar::{
    CollapseGroup, ExpandGroup, FocusSearch, NextWaitingSession, OpenBesideRequested,
    RenameSession, SelectFirstSession, SelectLastSession, SelectNextSession, SelectPreviousSession,
    SessionRequest, SessionSelected, Sidebar, ToggleArchive, ToggleArchiveView, ToggleGrouping,
    ToggleHiddenFolders, TogglePin, WINDOW_CONTEXT,
};
use crate::split::layout::{Layout, Opened};
use crate::split::pane::Pane;
use crate::startup::{self, FirstFrameProbe};
use crate::theme::{self, ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};
use navak_ipc::Event;

use crate::queue_view::QueueView;
use crate::switches_view::SwitchesView;

use crate::commands::model::Choice;
use crate::commands::{FocusStatusBar, OpenPalette, STATUS_CONTEXT, ShowKeys, Situation, Target};
use crate::palette_view::{PaletteRun, PaletteView};

/// Root view of the main window.
pub struct MainWindow {
    strings: &'static Strings,
    /// Armed only under `--measure-startup`; taken by the first render.
    probe: Option<FirstFrameProbe>,
    /// Whether the bridge should start after the first frame. Off while
    /// measuring startup, so a measurement never touches a running engine.
    bridge_wanted: bool,
    /// Whether the bridge may start the engine when it is not running.
    launch_engine: bool,
    scripted_input: bool,
    link: LinkState,
    /// The session panel; drawn as a cached view, so its redraws leave the
    /// rest of the window alone.
    sidebar: Entity<Sidebar>,
    /// The panes, one per session shown, in no particular order: where
    /// each stands says `layout`.
    panes: Vec<Pane>,
    voice_controls: crate::composer_view::dictation::Controls,
    voice_connection: u64,
    _voice_escape: Subscription,
    /// Where the panes stand and which has the focus.
    layout: Layout,
    /// Per slot: the last feed ticket used there and how many panes stood
    /// there, so a pane opened again in a slot never takes a late answer
    /// meant for the one before.
    slot_history: [(FeedTicket, u64); crate::split::layout::MAX_PANES],
    /// The saved layout, once read and put back (see `crate::split::view`).
    restore: crate::split::view::Restore,
    /// The dividers of the split.
    dividers: crate::split::view::Dividers,
    /// Holds focus when nothing else does, so the window's shortcuts work
    /// before the panel was ever clicked.
    focus_handle: FocusHandle,
    /// Armed only under `--bench-scroll`.
    bench: Option<ScrollBench>,
    /// Armed only under `--select=…`.
    select: Option<SelectProbe>,
    /// Armed only under `--search=…`.
    search: Option<SearchProbe>,
    /// Armed only under `--act=…`.
    act: Option<ActProbe>,
    /// Armed only under `--split-act=…`.
    split_probe: Option<crate::split::probe::SplitProbe>,
    /// Armed only under `--bench-feed` with `NAVAK_BENCH_PANES` set.
    split_bench: Option<crate::split::bench::SplitBench>,
    /// Answers of a pane without the focus that were held back.
    answers_held_back: u64,
    /// Engine events received so far that no view shows.
    engine_events: u64,
    /// Reconnections after which events may be missing. The session feed will
    /// re-read its state on each; nothing reads it yet.
    engine_gaps: u64,
    /// Dropping it stops the bridge thread (bounded wait).
    bridge: Option<Bridge>,
    /// Moves bridge updates into this view; dropped with it.
    _updates_task: Option<Task<()>>,
    /// Switches the theme when Windows switches between light and dark.
    _appearance: Subscription,
    /// Re-reads the contrast theme and the accent when the window comes back
    /// to the front: GPUI does not forward those changes.
    _activation: Subscription,
    /// Takes the panel's requests to the bridge and opens the sessions it
    /// selects.
    _sidebar: Vec<Subscription>,
    /// The right-hand panel: MCP servers and resources.
    side_panel: Entity<crate::side_panel::view::SidePanelView>,
    /// Takes the panel's calls to the bridge.
    _side_panel: Subscription,
    /// A GPUI overlay cannot cover a separately composed child HWND.
    _preview_overlays: Vec<Subscription>,
    /// The changes of the session in front: diff, git, worktrees.
    changes: Entity<crate::changes_view::ChangesView>,
    /// Takes its calls to the bridge and its worktree list to the rows.
    _changes: Vec<Subscription>,
    /// The files of the session in front: tree and viewer.
    pub(crate) files: Entity<crate::files_view::FilesView>,
    /// The handoff dialog and the sessions' lineage.
    pub(crate) handoff: Entity<crate::handoff::view::HandoffView>,
    /// Take their calls to the bridge and their events to the window.
    _files_and_handoff: Vec<Subscription>,
    /// The terminals of the session in front.
    pub(crate) terminal: Entity<crate::terminal_view::TerminalView>,
    /// Actions waiting for the owner's decision, and their journal.
    pub(crate) outbox: Entity<crate::outbox::view::OutboxView>,
    _outbox: Subscription,
    /// Tasks that run on a schedule.
    pub(crate) schedule: Entity<crate::schedule::view::ScheduleView>,
    _schedule: Subscription,
    /// The search of the history of sessions.
    pub(crate) history_search: Entity<crate::history_search::view::HistorySearchView>,
    _history_search: Subscription,
    /// The agents' subscription limits: the gauge and the details.
    pub(crate) limits: Entity<crate::limits::view::LimitsPanel>,
    _limits: Subscription,
    /// The model providers of the settings.
    pub(crate) providers: Entity<crate::providers::view::ProvidersPage>,
    _providers: Subscription,
    /// The tool rules: the list, the card and the check of a command.
    pub(crate) rules: Entity<crate::rules::view::RulesView>,
    _rules: Subscription,
    /// The skills, the memory and the instruction files.
    pub(crate) knowledge: Entity<crate::knowledge::view::KnowledgeView>,
    _knowledge: Subscription,
    /// Replies to clients: their steps up to the outbox.
    pub(crate) replies: Entity<crate::replies::view::RepliesView>,
    _replies: Subscription,
    /// The compatibility check of the agent CLI (a settings section).
    pub(crate) compat: Entity<crate::compat::view::CompatView>,
    _compat: Subscription,
    pub(crate) telegram: Entity<crate::settings_view::telegram::Page>,
    _telegram: Subscription,
    installed: Entity<crate::settings_view::plugins::Page>,
    _installed: Subscription,
    devices: Entity<crate::settings_view::devices::Page>,
    _devices: Subscription,
    /// The engine sends its engine-wide events to this window and the
    /// details of protocol 1.28 with its other events.
    engine_wide: bool,
    /// Takes its calls to the bridge.
    _terminal: Subscription,
    /// The command palette and the keys screen, over everything.
    palette: Entity<PaletteView>,
    /// Runs what the palette chose.
    _palette: Subscription,
    _palette_requests: Subscription,
    /// A new session under way (`crate::new_session::view`).
    pub(crate) new_session: crate::new_session::NewSession,
    /// The status bar, the last stop of `F6`.
    browser_stop: Option<navak_ipc::BrowserStopStatus>,
    desktop_card: Option<navak_ipc::DesktopCard>,
    desktop_problem: bool,
    desktop_deciding: bool,
    status_focus: FocusHandle,
    /// Updates of Navak: the status bar mark and the update commands.
    update: Entity<crate::update::view::UpdateView>,
    /// Redraws the status bar when the update mark changes.
    _update: Subscription,
    /// The settings screen (`Ctrl+,`), over everything.
    settings: Entity<crate::settings_view::SettingsView>,
}

impl MainWindow {
    /// The window view. `probe` arms the startup measurement; with
    /// `bridge_wanted` the link to the engine starts after the first frame
    /// and may start the engine itself when `launch_engine` is set.
    pub fn new(
        strings: &'static Strings,
        probe: Option<FirstFrameProbe>,
        bridge_wanted: bool,
        launch_engine: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // GPUI calls this on WM_SETTINGCHANGE "ImmersiveColorSet" when the
        // app mode really changed, with `window.appearance()` already updated.
        let appearance = cx.observe_window_appearance(window, |_, window, cx| {
            theme::follow_system(window.appearance(), cx);
        });
        let activation = cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            let active = window.is_window_active();
            this.side_panel
                .update(cx, |panel, cx| panel.preview_activation_changed(active, cx));
            if active {
                theme::refresh_system(cx);
            }
            // Back at the front, the request cards hold presses back again.
            for pane in &this.panes {
                if !active {
                    pane.composer
                        .update(cx, |field, cx| field.cancel_dictation(cx));
                }
                pane.requests
                    .update(cx, |requests, cx| requests.window_activated(active, cx));
            }
        });
        let sidebar = cx.new(|cx| Sidebar::new(strings, window, cx));
        let voice_escape = Self::listen_for_dictation_escape(window, cx);
        let sidebar_subscriptions = vec![
            cx.subscribe(&sidebar, |this, _, request: &SessionRequest, cx| {
                this.send_action(request.0.clone(), cx);
            }),
            cx.subscribe_in(
                &sidebar,
                window,
                |this, _, selected: &SessionSelected, window, cx| {
                    this.session_selected(selected.0.clone(), window, cx);
                },
            ),
            cx.subscribe_in(
                &sidebar,
                window,
                |this, _, beside: &OpenBesideRequested, window, cx| {
                    this.open_beside_session(beside.0.clone(), window, cx);
                },
            ),
        ];
        let first = Pane::new(0, 0, FeedTicket::first_of(0), strings, window, cx);
        let (compat, compat_subscription) = crate::compat::view::attach(cx);
        let side_panel = cx.new(|cx| {
            crate::side_panel::view::SidePanelView::new(
                strings,
                sidebar.clone(),
                first.requests.clone(),
                first.switches.clone(),
                compat.clone(),
                cx,
            )
        });
        let side_panel_subscription = cx.subscribe(
            &side_panel,
            |this, _, command: &crate::side_panel::view::PanelCommand, cx| {
                this.send_panel(command.0.clone(), cx);
            },
        );
        let changes = cx.new(|cx| crate::changes_view::ChangesView::new(strings, window, cx));
        let changes_subscriptions = vec![
            cx.subscribe(
                &changes,
                |this, _, command: &crate::changes_view::ChangesCommand, cx| {
                    this.send_changes(command.0.clone(), cx);
                },
            ),
            cx.subscribe(
                &changes,
                |this, _, _: &crate::changes_view::WorktreesChanged, cx| {
                    this.worktrees_changed(cx);
                },
            ),
        ];
        let (files, handoff, files_and_handoff) =
            crate::handoff::view::attach_files_and_handoff(strings, window, cx);
        let (terminal, terminal_subscription) = crate::terminal_view::attach(strings, cx);
        let (outbox, outbox_subscription) = crate::outbox::view::attach(strings, window, cx);
        let (schedule, schedule_subscription) = crate::schedule::view::attach(strings, window, cx);
        let (history_search, history_search_subscription) =
            crate::history_search::view::attach(strings, window, cx);
        let (limits, limits_subscription) = crate::limits::view::attach(strings, window, cx);
        let preview_window = cx.entity().downgrade();
        side_panel.update(cx, |panel, cx| {
            panel.preview_window = Some(preview_window);
            let links = crate::side_panel::cards::view::CardLinks {
                changes: changes.clone(),
                outbox: outbox.clone(),
                limits: limits.clone(),
            };
            panel.link_cards(links, first.feed.clone(), cx);
        });
        let (rules, rules_subscription) = crate::rules::view::attach(strings, window, cx);
        let (knowledge, knowledge_subscription) =
            crate::knowledge::view::attach(strings, window, cx);
        let (replies, replies_subscription) = crate::replies::view::attach(strings, window, cx);
        let (devices, devices_subscription) = crate::settings_view::devices::attach(cx);
        let (installed, installed_subscription) = crate::settings_view::plugins::attach(cx);
        let (telegram, telegram_subscription) = crate::settings_view::telegram::attach(window, cx);
        let palette = cx.new(|cx| PaletteView::new(strings, window, cx));
        let palette_requests = cx.subscribe_in(
            &palette,
            window,
            |this, palette, request: &crate::engine::PanelRequest, window, cx| {
                if !this.send_command(Command::Panel(request.clone())) {
                    palette.update(cx, |p, cx| {
                        p.plugin_answer(request.request, Err(ActionError::Unavailable), window, cx)
                    });
                }
            },
        );
        let palette_subscription =
            cx.subscribe_in(&palette, window, |this, _, run: &PaletteRun, window, cx| {
                this.run_choice(run, window, cx);
            });
        let status_focus = cx.focus_handle();
        let update = cx.new(|_| crate::update::view::UpdateView::new(strings, None));
        let update_subscription = cx.observe(&update, |_, _, cx| cx.notify());
        let (providers, providers_subscription) =
            crate::providers::view::attach(strings, window, cx);
        let settings = cx.new(|cx| {
            crate::settings_view::SettingsView::new(
                crate::settings_view::registry::Deps::new(strings, update.clone())
                    .with_providers(providers.clone())
                    .with_compat(compat.clone())
                    .with_devices(devices.clone())
                    .with_telegram(telegram.clone())
                    .with_plugins(installed.clone()),
                cx,
            )
        });
        let preview_overlays = vec![
            cx.observe(&palette, |this: &mut Self, _, cx| {
                this.preview_overlay_changed(cx)
            }),
            cx.observe(&settings, |this: &mut Self, _, cx| {
                this.preview_overlay_changed(cx)
            }),
            cx.observe(&handoff, |this: &mut Self, _, cx| {
                this.preview_overlay_changed(cx)
            }),
            cx.observe(&sidebar, |this: &mut Self, _, cx| {
                this.preview_overlay_changed(cx)
            }),
        ];
        let focus_handle = cx.focus_handle();
        let voice_controls =
            crate::composer_view::dictation::Controls::new(settings.read(cx).voice_model.clone());
        first.composer.update(cx, |field, _| {
            field.connect_dictation(voice_controls.clone())
        });
        window.focus(&focus_handle, cx);
        let mut slot_history = [(FeedTicket::default(), 0); crate::split::layout::MAX_PANES];
        for (slot, entry) in slot_history.iter_mut().enumerate() {
            *entry = (FeedTicket::first_of(slot as u8), 0);
        }
        Self {
            strings,
            probe,
            bridge_wanted,
            launch_engine,
            scripted_input: false,
            // Shown by the first frame without touching the pipe.
            link: LinkState::Connecting,
            sidebar,
            panes: vec![first],
            voice_controls,
            voice_connection: 0,
            _voice_escape: voice_escape,
            layout: Layout::new(),
            slot_history,
            restore: crate::split::view::Restore::default(),
            dividers: crate::split::view::Dividers::default(),
            focus_handle,
            bench: None,
            select: None,
            search: None,
            act: None,
            split_probe: None,
            split_bench: None,
            answers_held_back: 0,
            engine_events: 0,
            engine_gaps: 0,
            bridge: None,
            _updates_task: None,
            _appearance: appearance,
            _activation: activation,
            _sidebar: sidebar_subscriptions,
            _preview_overlays: preview_overlays,
            side_panel,
            _side_panel: side_panel_subscription,
            changes,
            _changes: changes_subscriptions,
            files,
            handoff,
            _files_and_handoff: files_and_handoff,
            terminal,
            _terminal: terminal_subscription,
            outbox,
            _outbox: outbox_subscription,
            schedule,
            _schedule: schedule_subscription,
            history_search,
            _history_search: history_search_subscription,
            limits,
            _limits: limits_subscription,
            providers,
            _providers: providers_subscription,
            rules,
            _rules: rules_subscription,
            knowledge,
            _knowledge: knowledge_subscription,
            replies,
            _replies: replies_subscription,
            compat,
            _compat: compat_subscription,
            telegram,
            _telegram: telegram_subscription,
            installed,
            _installed: installed_subscription,
            devices,
            _devices: devices_subscription,
            engine_wide: false,
            palette,
            _palette: palette_subscription,
            _palette_requests: palette_requests,
            new_session: crate::new_session::NewSession::new(),
            browser_stop: None,
            desktop_card: None,
            desktop_problem: false,
            desktop_deciding: false,
            status_focus,
            update,
            _update: update_subscription,
            settings,
        }
    }

    // --- Panes -----------------------------------------------------------------------

    /// The pane in `slot`, if one stands there.
    pub fn pane(&self, slot: u8) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.slot == slot)
    }

    /// The pane with the focus. One always stands.
    pub fn front(&self) -> &Pane {
        let slot = self.layout.focused_slot();
        // `panes` is never empty and follows `layout`.
        self.pane(slot).unwrap_or(&self.panes[0])
    }

    /// The panes in the order they stand.
    pub fn panes_in_order(&self) -> Vec<&Pane> {
        self.layout
            .panes()
            .iter()
            .filter_map(|entry| self.pane(entry.slot))
            .collect()
    }

    /// The layout of the panes.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Answers of a pane without the focus held back so far, for the check.
    pub fn answers_held_back(&self) -> u64 {
        self.answers_held_back
    }

    /// The pane that drew `request`.
    fn pane_of_request(&self, request: crate::engine::RequestId) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.asked(request))
    }

    /// Makes sure a pane stands in `slot`, a new one if none does.
    fn ensure_pane(&mut self, slot: u8, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane(slot).is_some() {
            return;
        }
        let index = usize::from(slot).min(self.slot_history.len() - 1);
        let (after, generation) = self.slot_history[index];
        let generation = generation + 1;
        self.slot_history[index].1 = generation;
        let pane = Pane::new(slot, generation, after, self.strings, window, cx);
        pane.composer.update(cx, |field, _| {
            field.connect_dictation(self.voice_controls.clone())
        });
        let lost = !matches!(
            self.link,
            LinkState::Connected { .. } | LinkState::Connecting
        );
        let link = self.link.clone();
        pane.feed
            .update(cx, |feed, cx| feed.set_link_down(lost, cx));
        pane.composer
            .update(cx, |composer, cx| composer.set_link_down(lost, window, cx));
        pane.queue
            .update(cx, |queue, cx| queue.set_link_down(lost, cx));
        pane.requests
            .update(cx, |requests, cx| requests.set_link(&link, cx));
        let rules = self.rules.read(cx).model().supported() == Some(true);
        pane.requests
            .update(cx, |requests, cx| requests.set_rules_supported(rules, cx));
        self.panes.push(pane);
    }

    /// Lets the pane in `slot` go: its feed's subscription ends on the
    /// bridge, and the slot remembers where its numbering stopped.
    fn drop_pane(&mut self, slot: u8, cx: &mut Context<Self>) {
        let Some(at) = self.panes.iter().position(|pane| pane.slot == slot) else {
            return;
        };
        let pane = self.panes.remove(at);
        if let Some(cancel) = pane
            .composer
            .update(cx, |field, cx| field.abandon_dictation(cx))
        {
            self.send_dictation(cancel, cx);
        }
        let ticket = pane.feed.read(cx).model().ticket().next();
        if let Some(entry) = self.slot_history.get_mut(usize::from(slot)) {
            entry.0 = ticket;
        }
        self.send_feed(Command::CloseFeed(ticket));
    }

    /// A session was selected in the panel: it shows in the pane with the
    /// focus, unless another pane shows it already, which then takes the
    /// focus.
    fn session_selected(
        &mut self,
        session: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = session else {
            let slot = self.layout.focused_slot();
            if let Some(id) = self.layout.focused().session.clone() {
                self.layout.forget(&id);
            }
            self.open_feed(slot, None, window, cx);
            self.save_layout(cx);
            return;
        };
        match self.layout.open(id.clone()) {
            Opened::Focused(_) => self.front_changed(window, cx),
            Opened::Shown(position) => {
                let slot = self.layout.panes()[position].slot;
                self.open_feed(slot, Some(id), window, cx);
            }
            Opened::Full => {}
        }
        self.save_layout(cx);
    }

    /// Opens `id` in a pane beside the others (`Ctrl+\`, the row's menu,
    /// `Alt+click`), or focuses the pane that shows it.
    fn open_beside_session(&mut self, id: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        match self.layout.open_beside(id.clone()) {
            Opened::Shown(position) => {
                let slot = self.layout.panes()[position].slot;
                self.ensure_pane(slot, window, cx);
                self.open_feed(slot, Some(id), window, cx);
                self.front_changed(window, cx);
                self.focus_front(window, cx);
            }
            Opened::Focused(_) => {
                self.front_changed(window, cx);
                self.focus_front(window, cx);
            }
            Opened::Full => {
                let note = gpui_kit::component::notification::Notification::new()
                    .message(self.strings.split.full);
                window.push_notification(note, cx);
            }
        }
        self.save_layout(cx);
    }

    /// Opens `id` beside the others, as `Alt+click` on its row does (the
    /// split check and measurement).
    pub fn open_beside_for_check(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_beside_session(id, window, cx);
    }

    /// `Ctrl+\`: the selected session beside the others.
    fn open_beside(
        &mut self,
        _: &crate::split::OpenBeside,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self
            .sidebar
            .read(cx)
            .selected_summary()
            .map(|s| s.id.clone())
        else {
            return;
        };
        self.open_beside_session(id, window, cx);
    }

    /// `Alt+1…4`: the focus to pane `position`, into its field when it has
    /// a session, else its feed.
    pub fn focus_pane(&mut self, position: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.focus_pane(position) {
            self.front_changed(window, cx);
            self.focus_front(window, cx);
            self.save_layout(cx);
        }
    }

    fn focus_pane_1(
        &mut self,
        _: &crate::split::FocusPane1,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_pane(0, w, cx);
    }

    fn focus_pane_2(
        &mut self,
        _: &crate::split::FocusPane2,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_pane(1, w, cx);
    }

    fn focus_pane_3(
        &mut self,
        _: &crate::split::FocusPane3,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_pane(2, w, cx);
    }

    fn focus_pane_4(
        &mut self,
        _: &crate::split::FocusPane4,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_pane(3, w, cx);
    }

    /// `Ctrl+W`: closes the pane with the focus; the last one stays.
    pub fn close_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(closed) = self.layout.close(self.layout.focus()) else {
            return;
        };
        self.drop_pane(closed.slot, cx);
        self.front_changed(window, cx);
        self.focus_front(window, cx);
        self.save_layout(cx);
    }

    fn close_pane_action(
        &mut self,
        _: &crate::split::ClosePane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_pane(window, cx);
    }

    /// `Ctrl+Shift+\`: one pane again, the one with the focus.
    pub fn leave_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.layout.is_split() {
            return;
        }
        for closed in self.layout.leave_split() {
            self.drop_pane(closed.slot, cx);
        }
        self.front_changed(window, cx);
        self.focus_front(window, cx);
        self.save_layout(cx);
    }

    fn leave_split_action(
        &mut self,
        _: &crate::split::LeaveSplit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_split(window, cx);
    }

    fn swap_panes(&mut self, _: &crate::split::SwapPanes, w: &mut Window, cx: &mut Context<Self>) {
        if self.layout.swap_with_next() {
            self.front_changed(w, cx);
            self.save_layout(cx);
        }
    }

    /// Focus moved into a view of the pane in `slot` (a click, `Tab`): it
    /// becomes the pane in front.
    pub(crate) fn pane_focused(&mut self, slot: u8, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.focused_slot() == slot {
            return;
        }
        if let Some(position) = self.layout.position_of_slot(slot)
            && self.layout.focus_pane(position)
        {
            self.front_changed(window, cx);
            self.save_layout(cx);
        }
    }

    /// The pane in front changed: the feeds behind keep less, the one in
    /// front is highlighted first and keeps the larger share of picture
    /// memory, the panel's selection and the right-hand panel follow it.
    fn front_changed(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.side_panel
            .update(cx, |panel, cx| panel.cancel_preview_pick(cx));
        let front = self.layout.focused_slot();
        let count = self.panes.len();
        let plan = crate::ui::title_bar::header_plan(count);
        for pane in &self.panes {
            let in_front = pane.slot == front;
            if !in_front {
                pane.composer
                    .update(cx, |field, cx| field.cancel_dictation(cx));
            }
            let limit = crate::split::view::media_share(in_front, count);
            pane.feed.update(cx, |feed, cx| {
                feed.set_background(!in_front && count > 1, cx);
                feed.set_media_limit(limit, cx);
                feed.set_own_header(plan.feed_header, cx);
            });
        }
        let pane = self.front();
        let (feed, switches, requests) = (
            pane.feed.clone(),
            pane.switches.clone(),
            pane.requests.clone(),
        );
        crate::code::view::set_front(Some(feed.entity_id()));
        self.side_panel
            .update(cx, |panel, cx| panel.follow_pane(requests, switches, cx));
        self.side_panel
            .update(cx, |panel, cx| panel.follow_feed(feed.clone(), cx));
        let session = self.layout.focused().session.clone();
        self.files
            .update(cx, |files, cx| files.follow(session.clone(), cx));
        self.terminal
            .update(cx, |terminal, cx| terminal.follow(session.clone(), cx));
        self.knowledge
            .update(cx, |view, cx| view.follow_artifacts(session.clone(), cx));
        self.side_panel
            .update(cx, |panel, cx| panel.follow_preview(session.clone(), cx));
        self.replies
            .update(cx, |replies, _| replies.follow(session.clone()));
        self.installed
            .update(cx, |page, cx| page.follow_session(session.clone(), cx));
        self.changes
            .update(cx, |changes, cx| changes.follow(session, cx));
        if let Some(id) = self.layout.focused().session.clone() {
            self.sidebar
                .update(cx, |sidebar, cx| sidebar.follow_pane(&id, cx));
        }
        cx.notify();
    }

    /// Keyboard focus into the pane in front: its field when it has a
    /// session, else its feed.
    fn focus_front(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.front();
        let (composer, feed) = (pane.composer.clone(), pane.feed.clone());
        let taken = composer.update(cx, |composer, cx| composer.take_focus(window, cx));
        if !taken {
            feed.update(cx, |feed, cx| feed.take_focus(window, cx));
        }
        composer.update(cx, |composer, cx| composer.focus_moved(window, cx));
    }

    /// Focus to the session panel.
    pub(crate) fn focus_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.sidebar.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    /// Keeps the layout in its file, in the background. Nothing is written
    /// before the saved one was read and put back.
    fn save_layout(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.restore.save(&self.layout) {
            cx.background_spawn(job).detach();
        }
    }

    /// Divider moved: the top row's share (`row` is `None`) or the left
    /// pane's share of a row.
    pub(crate) fn set_share(&mut self, row: Option<usize>, share: f32, cx: &mut Context<Self>) {
        match row {
            None => self.layout.set_top(share),
            Some(row) => self.layout.set_left(row, share),
        }
        self.save_layout(cx);
    }

    /// Puts the saved layout back once the list is in and the file read.
    fn restore_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar.read(cx).is_loaded() {
            return;
        }
        let sidebar = self.sidebar.read(cx);
        let Some(saved) = self.restore.take(|id| sidebar.summary_of(id).is_some()) else {
            return;
        };
        // The panes standing now go, the saved ones come.
        let standing: Vec<u8> = self.panes.iter().map(|pane| pane.slot).collect();
        for slot in standing {
            if saved.position_of_slot(slot).is_none() {
                self.drop_pane(slot, cx);
            }
        }
        self.layout = saved;
        let entries = self.layout.panes().to_vec();
        for entry in entries {
            self.ensure_pane(entry.slot, window, cx);
            self.open_feed(entry.slot, entry.session, window, cx);
        }
        self.front_changed(window, cx);
        tracing::info!(panes = self.layout.len(), "the split layout is back");
    }

    /// Arms the split check (`--split-act=…`): it starts once the list is
    /// in.
    pub fn with_split_checks(mut self, probe: Option<crate::split::probe::SplitProbe>) -> Self {
        self.split_probe = probe;
        self
    }

    /// The command palette, for probes.
    pub fn palette(&self) -> &Entity<PaletteView> {
        &self.palette
    }

    /// Arms the `--update-act` steps.
    pub fn with_update_checks(
        self,
        probe: Option<crate::update::probe::UpdateProbe>,
        cx: &mut Context<Self>,
    ) -> Self {
        self.update.update(cx, |update, _| update.arm(probe));
        self
    }

    /// Arms the palette check (`--palette-act=…`): it starts once the
    /// first full list is shown.
    pub fn with_palette_checks(
        self,
        probe: Option<crate::palette_view::probe::PaletteProbe>,
        cx: &mut Context<Self>,
    ) -> Self {
        self.palette.update(cx, |palette, _| palette.arm(probe));
        self
    }

    /// Where focus is, in a word: `palette`, `keys`, `side`, `status`,
    /// `feed`, `field`, `panel` or `other` (the window's root).
    pub fn focus_name(&self, window: &Window, cx: &gpui_kit::App) -> &'static str {
        let palette = self.palette.read(cx);
        if palette.keys_open() && palette.has_focus(window, cx) {
            "keys"
        } else if palette.has_focus(window, cx) {
            "palette"
        } else if self.focus_handle.is_focused(window) {
            "other"
        } else {
            match self.region(window, cx) {
                Region::Panel => "panel",
                Region::Feed => "feed",
                Region::Field => "field",
                Region::SidePanel => "side",
                Region::Status => "status",
            }
        }
    }

    /// Puts focus into `region` as `F6` would (the palette check).
    pub fn focus_region_for_check(
        &mut self,
        region: Region,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_region(region, window, cx);
        self.front_composer()
            .update(cx, |composer, cx| composer.focus_moved(window, cx));
    }

    fn front_composer(&self) -> Entity<ComposerView> {
        self.front().composer.clone()
    }

    fn front_feed(&self) -> Entity<FeedView> {
        self.front().feed.clone()
    }

    /// What the palette's conditions read.
    fn situation(&self, cx: &gpui_kit::App) -> Situation {
        Situation {
            selected: self.sidebar.read(cx).selected_summary().is_some(),
            open: self.front().composer.read(cx).session().is_some(),
            side_tab: self.side_panel.read(cx).host().shown(),
            panes: self.layout.len(),
        }
    }

    /// `Ctrl+K`: opens the palette over the window, or closes it.
    fn open_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.read(cx).is_open() {
            self.palette
                .update(cx, |palette, cx| palette.close(window, cx));
            return;
        }
        let situation = self.situation(cx);
        let sidebar = self.sidebar.read(cx);
        let sessions: Vec<(String, String, String, bool, bool)> = sidebar
            .shown_sessions()
            .into_iter()
            .map(|summary| {
                (
                    summary.id.0.clone(),
                    summary.title.clone(),
                    sidebar.project_name(summary.project_id).to_string(),
                    summary.pinned,
                    summary.archived,
                )
            })
            .collect();
        let corpus = crate::palette_view::corpus(self.strings, situation, sessions);
        let connected = self.link_connected();
        self.palette.update(cx, |palette, cx| {
            palette.open(corpus, window, cx);
            if connected {
                palette.discover_plugins(cx);
            }
        });
    }

    /// `Ctrl+/`: the keys screen, or closes it.
    fn show_keys(&mut self, _: &ShowKeys, window: &mut Window, cx: &mut Context<Self>) {
        self.palette
            .update(cx, |palette, cx| palette.toggle_keys(window, cx));
    }

    /// Focus to the status bar.
    fn stop_browser(
        &mut self,
        _: &crate::commands::StopBrowser,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.link_connected() {
            self.send_command(Command::Panel(crate::engine::PanelRequest {
                request: crate::engine::RequestId(u64::MAX - 2),
                op: crate::engine::PanelOp::BrowserStop,
            }));
        }
        cx.notify();
    }

    fn focus_status_bar(
        &mut self,
        _: &FocusStatusBar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_region(Region::Status, window, cx);
        self.front_composer()
            .update(cx, |composer, cx| composer.focus_moved(window, cx));
    }

    /// Runs what the palette chose. Focus is back where it was; a command
    /// goes to the node its handlers sit on, through
    /// `FocusHandle::dispatch_action`, after this update: some of them are
    /// this view's own listeners.
    fn run_choice(&mut self, run: &PaletteRun, window: &mut Window, cx: &mut Context<Self>) {
        let spec = match &run.choice {
            Choice::Session(id) => {
                let id = id.clone();
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.pick_id(&id, window, cx));
                // Picking a row as a click does moves focus into the panel;
                // from the palette focus stays where it was, so the field
                // writes to the session just opened.
                if let Some(focus) = &run.focus {
                    window.focus(focus, cx);
                    self.front_composer()
                        .update(cx, |composer, cx| composer.focus_moved(window, cx));
                }
                return;
            }
            Choice::Plugin { .. } => {
                let session = self.layout.focused().session.clone();
                self.palette
                    .update(cx, |p, cx| p.run_plugin(&run.choice, session, window, cx));
                return;
            }
            Choice::Command(id) => match crate::commands::spec_of(id) {
                Some(spec) => spec,
                None => return,
            },
            Choice::Agent(agent) => {
                if self.handoff_picking(cx) {
                    self.handoff_agent(*agent, window, cx);
                } else {
                    self.new_session_agent(*agent, window, cx);
                }
                return;
            }
            Choice::Folder(folder) => {
                self.new_session_folder(folder, false, window, cx);
                return;
            }
            Choice::WorktreeFolder(folder) => {
                self.new_session_folder(folder, true, window, cx);
                return;
            }
            Choice::Provider(index) => {
                if self.handoff_picking(cx) {
                    self.handoff_provider(*index, window, cx);
                } else {
                    self.new_session_provider(*index, window, cx);
                }
                return;
            }
            Choice::AcpCommand => {
                self.new_session_acp(window, cx);
                return;
            }
            Choice::AcpAdd => {
                self.new_session_acp_add(window, cx);
                return;
            }
        };
        let node = match spec.target {
            Target::Focused => run
                .focus
                .clone()
                .unwrap_or_else(|| self.focus_handle.clone()),
            Target::Sidebar => self.sidebar.read(cx).focus_handle(cx),
            Target::Feed => {
                let feed = self.front_feed();
                feed.update(cx, |feed, cx| feed.take_focus(window, cx));
                window
                    .focused(cx)
                    .unwrap_or_else(|| feed.read(cx).focus_handle(cx))
            }
            Target::Field => {
                let taken = self
                    .front_composer()
                    .update(cx, |composer, cx| composer.take_focus(window, cx));
                match window.focused(cx) {
                    Some(focused) if taken => focused,
                    _ => return,
                }
            }
            Target::SidePanel => {
                let handle = self.side_panel.read(cx).focus_handle.clone();
                window.focus(&handle, cx);
                handle
            }
        };
        self.front_composer()
            .update(cx, |composer, cx| composer.focus_moved(window, cx));
        let action = spec.action.make();
        window.defer(cx, move |window, cx| {
            node.dispatch_action(action.as_ref(), window, cx);
        });
    }

    /// The right-hand panel, for probes.
    pub fn side_panel(&self) -> &Entity<crate::side_panel::view::SidePanelView> {
        &self.side_panel
    }

    /// Arms the panel check (`--panel-act=…`): it starts once the MCP list
    /// of the first connection is read.
    pub fn with_panel_checks(
        self,
        probe: Option<crate::side_panel::probe::PanelProbe>,
        cx: &mut Context<Self>,
    ) -> Self {
        self.side_panel.update(cx, |panel, _| panel.arm(probe));
        self
    }

    /// The changes panel, for probes.
    pub fn changes(&self) -> &Entity<crate::changes_view::ChangesView> {
        &self.changes
    }

    /// Arms the changes check (`--changes-act=…`): it starts once a
    /// session shows in front.
    pub fn with_changes_checks(
        self,
        probe: Option<crate::changes_view::probe::ChangesProbe>,
        cx: &mut Context<Self>,
    ) -> Self {
        self.changes.update(cx, |changes, _| changes.arm(probe));
        self
    }

    /// Passes a call of the changes panel to the bridge; one that cannot go
    /// is answered "unavailable" at once, as the bridge would answer it.
    fn send_changes(&mut self, request: crate::engine::PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(Command::Panel(request)) {
            // Deferred: the panel may be the one emitting right now.
            let changes = self.changes.clone();
            cx.defer(move |cx| {
                changes.update(cx, |changes, cx| {
                    changes.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }

    /// The worktree list changed: the session rows' marks and the branch in
    /// the headers follow it.
    fn worktrees_changed(&mut self, cx: &mut Context<Self>) {
        let marked = self.changes.read(cx).worktrees().sessions();
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_worktrees(marked, cx));
        for pane in &self.panes {
            let branch = self
                .layout
                .panes()
                .iter()
                .find(|p| p.slot == pane.slot)
                .and_then(|p| {
                    p.session.as_ref().and_then(|id| {
                        self.changes
                            .read(cx)
                            .worktrees()
                            .branch_of(id)
                            .map(|branch| SharedString::from(branch.to_owned()))
                    })
                });
            pane.feed.update(cx, |feed, cx| feed.set_branch(branch, cx));
        }
    }

    /// A session was created: its worktree, if any, joins the list.
    pub(crate) fn refresh_worktrees(&mut self, cx: &mut Context<Self>) {
        self.changes
            .update(cx, |changes, cx| changes.refresh_worktrees(cx));
    }

    /// Passes a call of the right-hand panel to the bridge. Without a
    /// bridge, or with one that cannot take it, the panel hears at once
    /// that it did not go.
    fn send_panel(&mut self, request: crate::engine::PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        let sent = match &self.bridge {
            Some(bridge) => bridge.send(Command::Panel(request)).map_err(|error| {
                tracing::warn!(%error, "cannot pass a panel call to the engine bridge");
            }),
            None => Err(()),
        };
        if sent.is_err() {
            // Deferred: the panel may be the one emitting right now.
            let panel = self.side_panel.clone();
            cx.defer(move |cx| {
                panel.update(cx, |panel, cx| {
                    panel.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }

    /// The switches under the field of the pane in front, for probes.
    pub fn switches(&self) -> &Entity<SwitchesView> {
        &self.front().switches
    }

    /// Arms the switches check (`--switches-act=…`): it starts once a
    /// session's settings are read.
    pub fn with_switches_checks(
        self,
        probe: Option<crate::switches_view::probe::SwitchesProbe>,
        cx: &mut Context<Self>,
    ) -> Self {
        let probe = probe.map(|probe| probe.with_composer(self.front_composer()));
        self.front()
            .switches
            .update(cx, |switches, _| switches.arm(probe));
        self
    }

    /// Passes an operation of the switches of the pane in `slot` to the
    /// bridge. Without a bridge, or with one that cannot take it, the
    /// switches hear at once that it did not go, and keep the previous
    /// value.
    pub(crate) fn send_switch(
        &mut self,
        slot: u8,
        request: crate::engine::SwitchRequest,
        cx: &mut Context<Self>,
    ) {
        let id = request.request;
        let sent = match &self.bridge {
            Some(bridge) => bridge.send(Command::Switches(request)).map_err(|error| {
                tracing::warn!(%error, "cannot pass a switch operation to the engine bridge");
            }),
            None => Err(()),
        };
        if sent.is_err()
            && let Some(pane) = self.pane(slot)
        {
            pane.switches.update(cx, |switches, cx| {
                switches.on_answer(id, Err(ActionError::Unavailable), cx)
            });
        }
    }

    /// The message queue of the pane in front, for probes and measurements.
    pub fn queue(&self) -> &Entity<QueueView> {
        &self.front().queue
    }

    /// Arms the queue check (`--queue-act=…`): it starts once a session is
    /// open.
    pub fn with_queue_checks(
        self,
        probe: Option<crate::queue_view::probe::QueueProbe>,
        cx: &mut Context<Self>,
    ) -> Self {
        self.front().queue.update(cx, |queue, _| queue.arm(probe));
        self
    }

    /// Passes a queue operation of the pane in `slot` to the bridge.
    /// Without a bridge, or with one that cannot take it, the queue hears
    /// at once that it did not go.
    pub(crate) fn send_queue(
        &mut self,
        slot: u8,
        request: crate::engine::QueueRequest,
        cx: &mut Context<Self>,
    ) {
        let id = request.request;
        let sent = match &self.bridge {
            Some(bridge) => bridge.send(Command::Queue(request)).map_err(|error| {
                tracing::warn!(%error, "cannot pass a queue operation to the engine bridge");
            }),
            None => Err(()),
        };
        if sent.is_err()
            && let Some(pane) = self.pane(slot)
        {
            pane.queue.update(cx, |queue, cx| queue.refused(id, cx));
        }
    }

    /// Arms the check of the task strip and the next-step button
    /// (`--tasks-act=…`): it starts once the feed shows rows.
    pub fn with_tasks_probe(
        self,
        probe: Option<crate::tasks_view::probe::TasksProbe>,
        cx: &mut Context<Self>,
    ) -> Self {
        let probe = probe.map(|probe| probe.with_composer(self.front_composer()));
        self.front()
            .feed
            .update(cx, |feed, _| feed.tasks_mut().arm(probe));
        self
    }

    /// The feed of the pane in front, for probes and measurements.
    pub fn feed(&self) -> &Entity<FeedView> {
        &self.front().feed
    }

    /// The message field of the pane in front, for probes and
    /// measurements.
    pub fn composer(&self) -> &Entity<ComposerView> {
        &self.front().composer
    }

    /// The session panel, for probes and measurements.
    pub fn sidebar(&self) -> &Entity<Sidebar> {
        &self.sidebar
    }

    /// The request card of the pane in front, for probes and measurements.
    pub fn requests(&self) -> &Entity<RequestsView> {
        &self.front().requests
    }

    /// Arms the request card check (`--requests-act=…`): it starts once a
    /// card shows.
    pub fn with_requests_probe(
        self,
        probe: Option<crate::requests_view::probe::RequestsProbe>,
        cx: &mut Context<Self>,
    ) -> Self {
        let probe =
            probe.map(|probe| probe.with_window(self.front_composer(), self.sidebar.clone()));
        self.front()
            .requests
            .update(cx, |requests, _| requests.arm(probe));
        self
    }

    /// Passes a request of the card of the pane in `slot` to the bridge.
    /// An answer leaves only from the pane with the focus, for the session
    /// that pane shows (`crate::split::admit_answer`); a refused one, and
    /// one the bridge cannot take, is told to the card at once, which
    /// shows the request open again.
    pub(crate) fn send_answer(
        &mut self,
        slot: u8,
        request: ActionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.pane(slot) else {
            return;
        };
        let requests = pane.requests.clone();
        let shown = self
            .layout
            .position_of_slot(slot)
            .and_then(|position| self.layout.panes()[position].session.clone());
        let id = request.request;
        let admitted =
            crate::split::admit_answer(&request, slot, self.layout.focused_slot(), shown.as_ref());
        let sent = if !admitted {
            self.answers_held_back += 1;
            tracing::warn!(
                slot,
                "an answer from a pane without the focus was held back"
            );
            Err(())
        } else {
            match &self.bridge {
                Some(bridge) => bridge.send(Command::Act(request)).map_err(|error| {
                    tracing::warn!(%error, "cannot pass an answer to the engine bridge");
                }),
                None => Err(()),
            }
        };
        if sent.is_err() {
            requests.update(cx, |requests, cx| {
                requests.answer_done(id, Err(ActionError::Unavailable), window, cx);
            });
        }
    }

    /// Reads the open requests again when a row says its agent waits for
    /// the user and the cards know no request of it, or the other way
    /// round: the window follows the request events of the open sessions
    /// only, and the list's rows tell about the others.
    fn check_requests(
        &mut self,
        summary: &navak_core::model::SessionSummary,
        cx: &mut Context<Self>,
    ) {
        use navak_core::model::AttentionReason;
        let asks = summary.attention.as_ref().is_some_and(|attention| {
            matches!(
                attention.reason,
                AttentionReason::Permission | AttentionReason::Question
            )
        });
        let known = self.front().requests.read(cx).model().count(&summary.id) > 0;
        if asks != known
            && let Some(bridge) = &self.bridge
            && let Err(error) = bridge.send(Command::ReadRequests)
        {
            tracing::warn!(%error, "cannot ask the engine bridge for the requests");
        }
    }

    /// `F7`: focus to the request card of the pane in front.
    fn focus_request(&mut self, _: &FocusRequest, window: &mut Window, cx: &mut Context<Self>) {
        self.front()
            .requests
            .clone()
            .update(cx, |requests, cx| requests.take_focus(window, cx));
        self.front_composer()
            .update(cx, |composer, cx| composer.focus_moved(window, cx));
    }

    /// Shows the feed of `session` in the pane in `slot` with a header from
    /// the panel's data, and points the pane's field at it.
    fn open_feed(
        &mut self,
        slot: u8,
        session: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.pane(slot) else {
            return;
        };
        let (feed, composer, requests, queue, switches) = (
            pane.feed.clone(),
            pane.composer.clone(),
            pane.requests.clone(),
            pane.queue.clone(),
            pane.switches.clone(),
        );
        let target = session.as_ref().and_then(|id| {
            let state = self.sidebar.read(cx).summary_of(id)?.state;
            Some((id.clone(), state))
        });
        queue.update(cx, |queue, cx| queue.set_session(target.clone(), cx));
        let agent = session
            .as_ref()
            .and_then(|id| self.sidebar.read(cx).summary_of(id))
            .map(|summary| summary.agent);
        let shown_switches = session.clone();
        switches.update(cx, |switches, cx| {
            switches.set_session(shown_switches, agent, cx);
        });
        let hold = session.as_ref().and_then(|id| self.limit_hold_of(id, cx));
        queue.update(cx, |queue, cx| queue.set_limit_hold(hold, cx));
        let folder = session
            .as_ref()
            .and_then(|id| self.sidebar.read(cx).folder_of(id))
            .map(std::path::PathBuf::from);
        composer.update(cx, |composer, cx| {
            composer.set_session(target, window, cx);
            composer.set_folder(folder, cx);
        });
        if slot == self.layout.focused_slot() {
            let front = session.clone();
            self.files
                .update(cx, |files, cx| files.follow(front.clone(), cx));
            self.terminal
                .update(cx, |terminal, cx| terminal.follow(front.clone(), cx));
            self.knowledge
                .update(cx, |view, cx| view.follow_artifacts(front.clone(), cx));
            self.side_panel
                .update(cx, |panel, cx| panel.follow_preview(front.clone(), cx));
            self.replies
                .update(cx, |replies, _| replies.follow(front.clone()));
            self.installed
                .update(cx, |page, cx| page.follow_session(front.clone(), cx));
            self.changes
                .update(cx, |changes, cx| changes.follow(front, cx));
        }
        if let Some(id) = &session {
            self.want_lineage(id, cx);
        }
        let shown = session.clone();
        // The window follows request events of the open sessions only: what
        // the card knows of another was cached, so it is read again.
        let read = requests.update(cx, |requests, cx| requests.set_session(shown, window, cx));
        if read
            && let Some(bridge) = &self.bridge
            && let Err(error) = bridge.send(Command::ReadRequests)
        {
            tracing::warn!(%error, "cannot ask the engine bridge for the requests");
        }
        let selected = session.and_then(|id| {
            let sidebar = self.sidebar.read(cx);
            let summary = sidebar.summary_of(&id)?;
            let status = match state_group(summary) {
                StateGroup::Waiting => SessionStatus::Waiting,
                StateGroup::Working => SessionStatus::Working,
                StateGroup::Failed => SessionStatus::Error,
                StateGroup::Resting => SessionStatus::Sleeping,
            };
            let branch = self
                .changes
                .read(cx)
                .worktrees()
                .branch_of(&id)
                .map(|branch| SharedString::from(branch.to_owned()));
            let header = Header {
                title: summary.title.clone().into(),
                project: sidebar.project_name(summary.project_id),
                status,
                agent: summary.agent,
                branch,
                handed_from: self.handed_from_of(&id, cx),
            };
            Some((id, header))
        });
        feed.update(cx, |feed, cx| feed.select(selected, cx));
    }

    /// The window's strings.
    pub(crate) fn strings(&self) -> &'static Strings {
        self.strings
    }

    /// Passes `command` to the bridge; `false` when there is none or it
    /// cannot take it.
    pub(crate) fn send_command(&self, command: Command) -> bool {
        match &self.bridge {
            Some(bridge) => bridge
                .send(command)
                .map_err(|error| tracing::warn!(%error, "cannot pass a call to the engine bridge"))
                .is_ok(),
            None => false,
        }
    }

    /// Passes a request of a feed to the bridge. Without a bridge (a
    /// measurement of the first frame) there is nobody to ask.
    pub(crate) fn send_feed(&mut self, command: Command) {
        if let Some(bridge) = &self.bridge
            && let Err(error) = bridge.send(command)
        {
            tracing::warn!(%error, "cannot pass a feed request to the engine bridge");
        }
    }

    /// Which region holds focus; the feed and the field are those of the
    /// pane in front.
    fn region(&self, window: &Window, cx: &gpui_kit::App) -> Region {
        if self.side_panel.read(cx).has_focus(window, cx) {
            Region::SidePanel
        } else if self.status_focus.contains_focused(window, cx) {
            Region::Status
        } else if self
            .front()
            .feed
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            Region::Feed
        } else if self.front().composer.read(cx).has_focus(window, cx) {
            Region::Field
        } else {
            Region::Panel
        }
    }

    fn focus_region(&mut self, region: Region, window: &mut Window, cx: &mut Context<Self>) {
        match region {
            Region::Panel => self.focus_sidebar(window, cx),
            Region::Feed => self
                .front_feed()
                .update(cx, |feed, cx| feed.take_focus(window, cx)),
            Region::Field => {
                let taken = self
                    .front_composer()
                    .update(cx, |composer, cx| composer.take_focus(window, cx));
                if !taken {
                    // No session to write to: the field is skipped.
                    let next = next_region(Region::Field, true, self.side_panel_open(cx));
                    self.focus_region(next, window, cx);
                }
            }
            Region::SidePanel => {
                let handle = self.side_panel.read(cx).focus_handle.clone();
                window.focus(&handle, cx);
            }
            Region::Status => window.focus(&self.status_focus, cx),
        }
    }

    /// Whether a right-hand panel other than the MCP and resources one
    /// shows: the overview cards then give it their place.
    fn another_panel_open(&self, cx: &gpui_kit::App) -> bool {
        self.changes.read(cx).model().is_open()
            || self.files.read(cx).tree().is_open()
            || self.terminal.read(cx).model().is_open()
            || self.outbox.read(cx).model().is_open()
            || self.schedule.read(cx).model().is_open()
            || self.history_search.read(cx).model().is_open()
            || self.limits.read(cx).model().is_open()
            || self.rules.read(cx).model().is_open()
            || self.knowledge.read(cx).is_open()
            || self.replies.read(cx).model().is_open()
    }

    fn side_panel_open(&self, cx: &gpui_kit::App) -> bool {
        self.side_panel.read(cx).host().shown().is_some()
    }

    pub(crate) fn preview_overlay_open(&self, cx: &gpui_kit::App) -> bool {
        self.palette.read(cx).is_open()
            || self.palette.read(cx).keys_open()
            || self.settings.read(cx).is_open()
            || self.handoff.read(cx).model().dialog_open()
            || self.sidebar.read(cx).is_menu_open()
            || self.panes.iter().any(|pane| {
                pane.composer.read(cx).popup().is_open()
                    || pane.switches.read(cx).model().menu().is_some()
            })
    }

    pub(crate) fn preview_pick_field(
        &self,
        window: &Window,
        cx: &gpui_kit::App,
    ) -> Option<Entity<ComposerView>> {
        if !window.is_window_active() || self.preview_overlay_open(cx) {
            return None;
        }
        let field = &self.pane(self.layout.focused_slot())?.composer;
        let composer = field.read(cx);
        (composer.session().is_some()
            && !composer.is_sending()
            && !composer.input().read(cx).is_composing()
            && !matches!(
                composer.phase(),
                crate::composer::Phase::NoSession | crate::composer::Phase::Offline
            ))
        .then(|| field.clone())
    }

    pub(crate) fn preview_modal_open(window: &mut Window, cx: &mut gpui_kit::App) -> bool {
        window.root::<gpui_kit::base::Root>().flatten().is_some()
            && (window.has_active_dialog(cx) || window.has_active_sheet(cx))
    }

    fn preview_overlay_changed(&mut self, cx: &mut Context<Self>) {
        if self.side_panel.read(cx).preview_page_active() && self.preview_overlay_open(cx) {
            self.side_panel
                .update(cx, |panel, cx| panel.cover_preview_page(cx));
        }
    }

    /// `F6`: focus to the next region: panel, feed, field, the right-hand
    /// panel when open, the status bar, panel.
    fn focus_feed(&mut self, _: &FocusFeed, window: &mut Window, cx: &mut Context<Self>) {
        let next = next_region(self.region(window, cx), true, self.side_panel_open(cx));
        self.focus_region(next, window, cx);
        self.front_composer()
            .update(cx, |composer, cx| composer.focus_moved(window, cx));
    }

    /// `Shift+F6`: focus to the previous region.
    fn focus_previous(
        &mut self,
        _: &FocusPreviousRegion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let side = self.side_panel_open(cx);
        let mut previous = next_region(self.region(window, cx), false, side);
        if previous == Region::Field && self.front().composer.read(cx).session().is_none() {
            previous = next_region(Region::Field, false, side);
        }
        self.focus_region(previous, window, cx);
        self.front_composer()
            .update(cx, |composer, cx| composer.focus_moved(window, cx));
    }

    /// Arms the field check (`--composer-act=…`) and the field measurement
    /// (`--bench-composer`): both start once a session is open.
    pub fn with_composer_checks(
        self,
        probe: Option<crate::composer_view::probe::ComposerProbe>,
        bench: Option<crate::composer_view::bench::ComposerBench>,
        cx: &mut Context<Self>,
    ) -> Self {
        let probe = probe.map(|probe| probe.with_feed(self.front_feed()));
        self.front_composer()
            .update(cx, |composer, _| composer.arm(probe, bench));
        self
    }

    /// Passes a message of the field of the pane in `slot` to the bridge.
    /// Without a bridge, or with one that cannot take it, the field hears
    /// at once that it did not go, and keeps its text.
    pub(crate) fn send_message(
        &mut self,
        slot: u8,
        request: ActionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.pane(slot) else {
            return;
        };
        let (composer, switches) = (pane.composer.clone(), pane.switches.clone());
        let id = request.request;
        if matches!(request.action, crate::engine::SessionAction::Send(_)) {
            switches.update(cx, |switches, cx| {
                switches.message_sent(&request.session, cx);
            });
        }
        let sent = match &self.bridge {
            Some(bridge) => bridge.send(Command::Act(request)).map_err(|error| {
                tracing::warn!(%error, "cannot pass a message to the engine bridge");
            }),
            None => Err(()),
        };
        if sent.is_err() {
            composer.update(cx, |composer, cx| {
                composer.send_done(id, Err(ActionError::Unavailable), window, cx);
            });
        }
    }

    /// The panel's state of the sessions the fields write to, after the
    /// panel took an update.
    fn sync_composer_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panes: Vec<(Entity<ComposerView>, Entity<QueueView>)> = self
            .panes
            .iter()
            .map(|pane| (pane.composer.clone(), pane.queue.clone()))
            .collect();
        for (composer, queue) in panes {
            let Some(id) = composer.read(cx).session().cloned() else {
                continue;
            };
            let Some(state) = self.sidebar.read(cx).summary_of(&id).map(|s| s.state) else {
                continue;
            };
            let folder = self
                .sidebar
                .read(cx)
                .folder_of(&id)
                .map(std::path::PathBuf::from);
            composer.update(cx, |composer, cx| {
                composer.set_state(state, window, cx);
                composer.set_folder(folder, cx);
            });
            queue.update(cx, |queue, cx| queue.set_state(state, cx));
        }
    }

    /// Arms the feed check (`--feed-act=…`) and the feed measurement
    /// (`--bench-feed`): both start once a session's feed is shown. With
    /// `NAVAK_BENCH_PANES` set the measurement opens that many panes and
    /// measures them together (`crate::split::bench`).
    pub fn with_feed_checks(
        mut self,
        probe: Option<crate::feed_view::probe::FeedProbe>,
        bench: Option<crate::feed_view::bench::FeedBench>,
        cx: &mut Context<Self>,
    ) -> Self {
        let bench = match (bench, crate::split::bench::SplitBench::from_env()) {
            (Some(_), Some(split)) => {
                self.split_bench = Some(split);
                None
            }
            (bench, _) => bench,
        };
        let sidebar = self.sidebar.clone();
        self.front_feed().update(cx, |feed, _| {
            feed.arm(probe, bench.map(|bench| (bench, sidebar)));
        });
        self
    }

    /// Arms the action check (`--act=…`): its steps run once the first
    /// full list is shown.
    pub fn with_act_probe(mut self, probe: Option<ActProbe>) -> Self {
        self.act = probe;
        self
    }

    /// Passes an action of the panel to the bridge. Without a bridge, or
    /// with one that cannot take it, the panel hears at once that the engine
    /// is unavailable; it never waits for an answer that cannot come.
    fn send_action(&mut self, request: ActionRequest, cx: &mut Context<Self>) {
        let id = request.request;
        let sent = match &self.bridge {
            Some(bridge) => bridge.send(Command::Act(request)).map_err(|error| {
                tracing::warn!(%error, "cannot pass an action to the engine bridge");
            }),
            None => Err(()),
        };
        if sent.is_err() {
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.action_done(id, Err(ActionError::Unavailable), cx);
            });
        }
    }

    /// Arms the scroll measurement (`--bench-scroll`): it starts once the
    /// first full list is shown and closes the window when done.
    pub fn with_scroll_bench(mut self, bench: Option<ScrollBench>) -> Self {
        self.bench = bench;
        self
    }

    /// Arms the keyboard selection check (`--select=…`): its steps run once
    /// the first full list is shown.
    pub fn with_select_probe(mut self, probe: Option<SelectProbe>) -> Self {
        self.select = probe;
        self
    }

    /// Arms the search check (`--search=…`): the query is typed once the
    /// first full list is shown.
    pub fn with_search_probe(mut self, probe: Option<SearchProbe>) -> Self {
        self.search = probe;
        self
    }

    /// Groups the session list by state (the default) or by project.
    pub fn with_grouping(self, grouping: Grouping, cx: &mut Context<Self>) -> Self {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_grouping(grouping, cx));
        self
    }

    /// Starts the bridge thread and the task that applies its updates here.
    fn start_bridge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update
            .update(cx, |update, cx| update.start(window, cx));
        // The saved layout is read next to the bridge, never before the
        // first frame.
        if let Some(path) = self.restore.begin() {
            cx.spawn(async move |this, cx| {
                let read = cx
                    .background_executor()
                    .spawn(async move { crate::split::view::read_file(&path) });
                let bytes = read.await;
                let _ = this.update(cx, |this, cx| this.layout_read(bytes, cx));
            })
            .detach();
        }
        let config = ClientConfig::new("navak-app", env!("CARGO_PKG_VERSION"));
        let mut options = Options::new(config, self.launch_engine);
        options.dictation = if self.scripted_input {
            crate::engine::DictationInput::Scripted
        } else {
            crate::engine::DictationInput::Manual
        };
        let (bridge, mut updates) = match Bridge::spawn(options) {
            Ok(started) => started,
            Err(error) => {
                tracing::error!(%error, "cannot start the engine bridge thread");
                self.set_link(LinkState::Unavailable(UnavailableReason::Failed), cx);
                return;
            }
        };
        // The list needs summaries only: streamed turn output of every
        // session would be parsed and thrown away.
        if let Err(error) = bridge.send(Command::FollowSummaries) {
            tracing::error!(%error, "cannot ask the engine bridge for the session list");
        }
        if let Err(error) = bridge.send(Command::FollowRequests) {
            tracing::error!(%error, "cannot ask the engine bridge for the requests");
        }
        // The outbox, limits, schedule and rules of every session, without
        // the streamed output of any.
        if let Err(error) = bridge.send(Command::FollowEngine) {
            tracing::error!(%error, "cannot ask the engine bridge for its events");
        }
        // `updates` is a runtime-agnostic tokio channel; awaiting it on GPUI's
        // foreground executor wakes the interface thread only when something
        // arrives, so an idle link costs no frames.
        self._updates_task = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(update) = updates.recv().await {
                let applied = this.update_in(cx, |view, window, cx| view.apply(update, window, cx));
                if applied.is_err() {
                    break;
                }
            }
        }));
        self.bridge = Some(bridge);
    }

    /// The saved layout's bytes arrived (or there is none): it is put back
    /// once the list is in.
    pub(crate) fn layout_read(&mut self, bytes: Option<Vec<u8>>, cx: &mut Context<Self>) {
        self.restore.arrived(bytes);
        cx.notify();
    }

    /// Fallback for engines that report a subscription hold without its details.
    fn limit_hold_of(
        &self,
        id: &SessionId,
        cx: &gpui_kit::App,
    ) -> Option<crate::limits::LimitHold> {
        let summary = self.sidebar.read(cx).summary_of(id)?;
        if summary.provider.is_some() {
            return None;
        }
        let agent = summary.agent;
        Some(
            self.limits
                .read(cx)
                .model()
                .hold_for(agent)
                .unwrap_or(crate::limits::LimitHold {
                    agent,
                    resume_at: None,
                }),
        )
    }

    /// Each pane's queue takes again whose limit would hold it.
    pub(crate) fn sync_limit_holds(&mut self, cx: &mut Context<Self>) {
        let queues = self.all(|pane| &pane.queue);
        for queue in queues {
            let hold = queue
                .read(cx)
                .session()
                .and_then(|id| self.limit_hold_of(id, cx));
            queue.update(cx, |queue, cx| queue.set_limit_hold(hold, cx));
        }
    }

    /// Each pane's request card.
    pub(crate) fn all_requests(&self) -> Vec<Entity<crate::requests_view::RequestsView>> {
        self.all(|pane| &pane.requests)
    }

    /// Each pane's entities, for handing an update to all of them.
    fn all<T>(&self, pick: impl Fn(&Pane) -> &Entity<T>) -> Vec<Entity<T>> {
        self.panes.iter().map(|pane| pick(pane).clone()).collect()
    }

    fn apply(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::EngineEvents(on) => {
                self.engine_wide = on;
                self.outbox
                    .update(cx, |outbox, cx| outbox.set_engine_events(on, cx));
                self.limits
                    .update(cx, |limits, _| limits.set_engine_events(on));
                self.schedule
                    .update(cx, |schedule, _| schedule.set_engine_events(on));
                self.rules
                    .update(cx, |rules, _| rules.set_engine_events(on));
            }
            Update::BrowserStatus(status) => {
                self.browser_stop = status;
                cx.notify();
            }
            Update::Panel {
                request: crate::engine::RequestId(id),
                ..
            } if id == u64::MAX - 2 => {
                // The live status poll owns the indicator, including after a host disconnects.
            }
            Update::DictationReady(connection) => {
                if let Some(bridge) = self.bridge.as_mut() {
                    bridge.enable_dictation(connection);
                }
            }
            Update::Panel {
                outcome: Ok(crate::engine::PanelReply::DesktopCard(card)),
                ..
            } => {
                self.desktop_card = card;
                self.desktop_problem = false;
                cx.notify();
            }
            Update::Panel {
                request: crate::engine::RequestId(u64::MAX),
                outcome,
            } => {
                self.desktop_deciding = false;
                self.desktop_problem = self.desktop_card.is_none()
                    && !matches!(outcome, Ok(crate::engine::PanelReply::Done));
                cx.notify();
            }
            Update::State(state) => {
                if !matches!(state, LinkState::Connected { .. }) {
                    self.browser_stop = None;
                    self.desktop_card = None;
                    self.desktop_problem = false;
                    self.desktop_deciding = false;
                }
                if matches!(self.link, LinkState::Connected { .. })
                    && !matches!(state, LinkState::Connected { .. })
                {
                    self.voice_connection += 1;
                    for pane in &self.panes {
                        pane.composer
                            .update(cx, |field, cx| field.abandon_dictation(cx));
                    }
                    self.side_panel
                        .update(cx, |panel, cx| panel.preview_disconnected(cx));
                }
                let down = matches!(state, LinkState::Unavailable(_));
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.set_engine_down(down, cx));
                let lost = !matches!(state, LinkState::Connected { .. } | LinkState::Connecting);
                for pane in &self.panes {
                    pane.feed
                        .update(cx, |feed, cx| feed.set_link_down(lost, cx));
                    pane.composer
                        .update(cx, |composer, cx| composer.set_link_down(lost, window, cx));
                    pane.queue
                        .update(cx, |queue, cx| queue.set_link_down(lost, cx));
                    pane.requests
                        .update(cx, |requests, cx| requests.set_link(&state, cx));
                }
                if matches!(state, LinkState::Connected { .. }) {
                    self.side_panel
                        .update(cx, |panel, cx| panel.on_connected(cx));
                    self.changes
                        .update(cx, |changes, cx| changes.on_connected(cx));
                    self.files.update(cx, |files, cx| files.on_connected(cx));
                    self.terminal
                        .update(cx, |terminal, cx| terminal.on_connected(cx));
                    self.outbox.update(cx, |outbox, cx| outbox.on_connected(cx));
                    self.schedule
                        .update(cx, |schedule, cx| schedule.on_connected(cx));
                    self.history_search
                        .update(cx, |search, cx| search.on_connected(cx));
                    self.limits.update(cx, |limits, cx| limits.on_connected(cx));
                    self.rules.update(cx, |rules, cx| rules.on_connected(cx));
                    let session = self.layout.focused().session.clone();
                    self.knowledge
                        .update(cx, |view, cx| view.artifact_connected(session, window, cx));
                    self.replies
                        .update(cx, |replies, cx| replies.on_connected(cx));
                }
                self.update
                    .update(cx, |update, cx| update.link_changed(&state, window, cx));
                if self.link != state {
                    self.palette.update(cx, |p, cx| {
                        p.invalidate_plugins(
                            matches!(state, LinkState::Connected { .. }),
                            window,
                            cx,
                        )
                    });
                }
                self.set_link(state, cx);
            }
            Update::Event(Event::SecretsFingerprints(prints)) => {
                crate::secrets::Redaction::take_known(&prints, cx);
                let connected = self.link_connected();
                self.palette
                    .update(cx, |p, cx| p.invalidate_plugins(connected, window, cx));
            }
            Update::Event(event) if event.is_summary() => {
                if let Event::SummaryRemoved { session_id, .. } = &event {
                    for pane in &self.panes {
                        pane.composer
                            .update(cx, |composer, _| composer.forget(session_id));
                        pane.requests
                            .update(cx, |requests, cx| requests.forget(session_id, window, cx));
                    }
                    if self.layout.is_split()
                        && let Some(position) = self.layout.position_of(session_id)
                    {
                        // A pane of a session that is gone closes; the one
                        // pane left stands empty instead (the panel's own
                        // selection empties it).
                        if let Some(closed) = self.layout.close(position) {
                            self.drop_pane(closed.slot, cx);
                            self.front_changed(window, cx);
                            self.save_layout(cx);
                        }
                    }
                }
                if let Event::SummaryChanged { summary, .. } = &event {
                    self.check_requests(summary, cx);
                }
                if matches!(event, Event::SummaryChanged { .. }) {
                    // A turn that ended may have brought new limits.
                    self.limits.update(cx, |limits, cx| limits.nudge(cx));
                }
                if let Event::SummaryChanged { summary, .. } = &event {
                    // The session's working tree may have changed.
                    let id = summary.id.clone();
                    self.side_panel
                        .update(cx, |panel, cx| panel.cards_summary_changed(&id, cx));
                }
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.apply_event(event, cx));
                self.sync_composer_state(window, cx);
                self.open_created(window, cx);
                self.open_handed_off(window, cx);
            }
            Update::Event(Event::SessionEvent {
                session_id,
                event,
                seq,
                at,
            }) => {
                // Only the pane that shows the session takes it.
                let feed = self
                    .layout
                    .position_of(&session_id)
                    .and_then(|position| self.pane(self.layout.panes()[position].slot))
                    .map(|pane| pane.feed.clone());
                if let Some(feed) = feed {
                    feed.update(cx, |feed, cx| {
                        feed.on_event(&session_id, seq, at, event, cx);
                    });
                }
            }
            Update::Feed { ticket, update } => {
                if let Some(pane) = self.pane(ticket.slot()) {
                    pane.feed
                        .clone()
                        .update(cx, |feed, cx| feed.on_update(ticket, update, cx));
                }
            }
            Update::Event(event) if crate::providers::view::ProvidersPage::wants(&event) => {
                self.providers
                    .update(cx, |providers, cx| providers.on_event(&event, cx));
                self.schedule
                    .update(cx, |schedule, cx| schedule.on_event(&event, cx));
                self.limits
                    .update(cx, |limits, cx| limits.on_providers(&event, cx));
                self.telegram
                    .update(cx, |page, cx| page.providers_changed(&event, cx));
                self.changes
                    .update(cx, |changes, cx| changes.on_event(&event, cx));
                for switches in self.all(|pane| &pane.switches) {
                    switches.update(cx, |switches, cx| switches.on_event(&event, cx));
                }
            }
            Update::Event(event) if QueueView::wants(&event) => {
                if matches!(event, Event::SessionRuntime { .. }) {
                    // A hold set or lifted, or a turn's end: the limits may
                    // be new (read only from an engine without its events).
                    self.limits.update(cx, |limits, cx| limits.nudge(cx));
                    let engine_events = self.engine_wide;
                    for switches in self.all(|pane| &pane.switches) {
                        switches.update(cx, |switches, cx| {
                            switches.on_runtime(&event, engine_events, cx);
                        });
                    }
                }
                for queue in self.all(|pane| &pane.queue) {
                    queue.update(cx, |queue, cx| queue.on_event(&event, cx));
                }
            }
            Update::Event(event) if SwitchesView::wants(&event) => {
                for switches in self.all(|pane| &pane.switches) {
                    switches.update(cx, |switches, cx| switches.on_event(&event, cx));
                }
            }
            Update::Event(event) if crate::changes_view::ChangesView::wants(&event) => {
                self.changes
                    .update(cx, |changes, cx| changes.on_event(&event, cx));
            }
            Update::Event(event) if crate::outbox::view::OutboxView::wants(&event) => {
                self.outbox
                    .update(cx, |outbox, cx| outbox.on_event(&event, cx));
            }
            Update::Panel { request, outcome }
                if crate::composer_view::dictation::owns(request) =>
            {
                self.dictation_answer(request, outcome, window, cx);
            }
            Update::Panel { request, outcome }
                if crate::outbox::view::OutboxView::owns(request) =>
            {
                self.outbox
                    .update(cx, |outbox, cx| outbox.on_answer(request, outcome, cx));
            }
            Update::Event(event) if crate::schedule::view::ScheduleView::wants(&event) => {
                self.schedule
                    .update(cx, |schedule, cx| schedule.on_event(&event, cx));
            }
            Update::Panel { request, outcome }
                if crate::schedule::view::ScheduleView::owns(request) =>
            {
                self.schedule
                    .update(cx, |schedule, cx| schedule.on_answer(request, outcome, cx));
            }
            Update::Panel { request, outcome }
                if crate::history_search::view::HistorySearchView::owns(request) =>
            {
                self.history_search
                    .update(cx, |search, cx| search.on_answer(request, outcome, cx));
            }
            Update::Panel { request, outcome }
                if crate::limits::view::LimitsPanel::owns(request) =>
            {
                self.limits
                    .update(cx, |limits, cx| limits.on_answer(request, outcome, cx));
            }
            Update::Event(event @ Event::LimitsChanged { .. }) => {
                self.limits
                    .update(cx, |limits, cx| limits.on_event(&event, cx));
            }
            Update::Panel { request, outcome }
                if crate::providers::view::ProvidersPage::owns(request) =>
            {
                self.providers.update(cx, |providers, cx| {
                    providers.on_answer(request, outcome, window, cx);
                });
            }
            Update::Panel { request, outcome }
                if crate::knowledge::view::KnowledgeView::owns(request) =>
            {
                self.knowledge.update(cx, |knowledge, cx| {
                    knowledge.on_answer(request, outcome, window, cx);
                });
            }
            Update::Panel { request, outcome } if crate::rules::view::RulesView::owns(request) => {
                self.rules
                    .update(cx, |rules, cx| rules.on_answer(request, outcome, cx));
            }
            Update::Event(event) if crate::rules::view::RulesView::wants(&event) => {
                self.rules
                    .update(cx, |rules, cx| rules.on_event(&event, cx));
            }
            Update::Event(event) if crate::replies::view::RepliesView::wants(&event) => {
                self.replies
                    .update(cx, |replies, cx| replies.on_event(&event, cx));
            }
            Update::Event(event) if crate::compat::view::CompatView::wants(&event) => {
                self.compat
                    .update(cx, |compat, cx| compat.on_event(&event, cx));
            }
            Update::Panel { request, outcome }
                if crate::replies::view::RepliesView::owns(request) =>
            {
                self.replies.update(cx, |replies, cx| {
                    replies.on_answer(request, outcome, window, cx);
                });
            }
            Update::Panel { request, outcome } if crate::palette_view::plugins::owns(request) => {
                self.palette
                    .update(cx, |p, cx| p.plugin_answer(request, outcome, window, cx));
            }
            Update::Panel { request, outcome } if crate::settings_view::plugins::owns(request) => {
                self.installed.update(cx, |page, cx| {
                    page.answer(request, outcome, self.strings.secrets.lang, window, cx)
                });
            }
            Update::Panel { request, outcome } if crate::settings_view::devices::owns(request) => {
                self.devices
                    .update(cx, |page, cx| page.answer(request, outcome, cx));
            }
            Update::Panel { request, outcome } if crate::settings_view::telegram::owns(request) => {
                self.telegram
                    .update(cx, |page, cx| page.answer(request, outcome, cx));
            }
            Update::Panel { request, outcome }
                if crate::compat::view::CompatView::owns(request) =>
            {
                self.compat
                    .update(cx, |compat, cx| compat.on_answer(request, outcome, cx));
            }
            Update::Event(event) if crate::side_panel::view::SidePanelView::wants(&event) => {
                self.side_panel
                    .update(cx, |panel, cx| panel.on_event(&event, cx));
            }
            Update::Panel { request, outcome }
                if crate::changes_view::ChangesView::owns(request) =>
            {
                self.changes
                    .update(cx, |changes, cx| changes.on_answer(request, outcome, cx));
            }
            Update::Panel { request, outcome } if crate::new_session::NewSession::owns(request) => {
                self.new_session_answered(request, outcome, window, cx);
            }
            Update::Panel { request, outcome } if crate::files_view::FilesView::owns(request) => {
                self.files
                    .update(cx, |files, cx| files.on_answer(request, outcome, cx));
            }
            Update::Panel { request, outcome }
                if crate::handoff::view::HandoffView::owns(request) =>
            {
                self.handoff_answered(request, outcome, window, cx);
            }
            Update::Panel { request, outcome }
                if crate::terminal_view::TerminalView::owns(request) =>
            {
                self.terminal
                    .update(cx, |terminal, cx| terminal.on_answer(request, outcome, cx));
            }
            Update::Event(Event::TerminalOutput(output)) => {
                self.terminal
                    .update(cx, |terminal, cx| terminal.on_output(*output, cx));
            }
            Update::Event(Event::TerminalExited { id, code, .. }) => {
                self.terminal
                    .update(cx, |terminal, cx| terminal.on_exited(&id, code, cx));
            }
            Update::Event(Event::FilesChanged {
                session_id, path, ..
            }) => {
                self.files
                    .update(cx, |files, cx| files.on_changed(&session_id, &path, cx));
            }
            Update::Panel { request, outcome }
                if self.side_panel.read(cx).owns_preview_pick(request) =>
            {
                let picked = self.side_panel.update(cx, |panel, cx| {
                    panel.preview_pick_answer(request, outcome, cx)
                });
                if let Some((recipient, element)) = picked
                    && !Self::preview_modal_open(window, cx)
                    && let Some(front) = self.preview_pick_field(window, cx)
                {
                    recipient.deliver(&front, element, window, cx);
                }
            }
            Update::Panel { request, outcome } => {
                self.side_panel.update(cx, |panel, cx| {
                    panel.on_panel_answer_in_window(request, outcome, window, cx)
                });
            }
            Update::Switches { request, outcome } => {
                // Every supported engine returns Session.cwd in the read the
                // switches already make. Project paths may be grouping roots.
                if let Ok(crate::engine::SwitchReply::Read(snapshot)) = &outcome
                    && self.sidebar.update(cx, |sidebar, cx| {
                        sidebar.read_session_folder(&self.layout, &snapshot.session, cx)
                    })
                {
                    self.sync_composer_state(window, cx);
                }
                if let Some(pane) = self.pane_of_request(request) {
                    pane.switches
                        .clone()
                        .update(cx, |switches, cx| switches.on_answer(request, outcome, cx));
                }
            }
            Update::Queue { request, outcome } => {
                if let Some(pane) = self.pane_of_request(request) {
                    pane.queue
                        .clone()
                        .update(cx, |queue, cx| queue.on_answer(request, outcome, cx));
                }
            }
            Update::Event(Event::RequestOpened { request }) => {
                for requests in self.all(|pane| &pane.requests) {
                    let request = (*request).clone();
                    requests.update(cx, |requests, cx| requests.on_opened(request, window, cx));
                }
            }
            Update::Event(Event::RequestClosed {
                session_id,
                request_id,
                reason,
            }) => {
                for requests in self.all(|pane| &pane.requests) {
                    requests.update(cx, |requests, cx| {
                        requests.on_closed(&session_id, &request_id, reason, window, cx);
                    });
                }
            }
            Update::Requests(list) => {
                for requests in self.all(|pane| &pane.requests) {
                    let list = list.clone();
                    requests.update(cx, |requests, cx| requests.apply_list(list, window, cx));
                }
            }
            Update::Event(Event::SessionCommands { session_id }) => {
                for composer in self.all(|pane| &pane.composer) {
                    composer.update(cx, |composer, cx| {
                        composer.commands_changed(&session_id, cx);
                    });
                }
            }
            Update::Event(Event::SessionPromptSuggestion {
                session_id,
                text,
                turn_id,
            }) => {
                for feed in self.all(|pane| &pane.feed) {
                    feed.update(cx, |feed, cx| {
                        crate::tasks_view::offer(feed, &session_id, &text, turn_id.as_deref(), cx);
                    });
                }
            }
            // Counted only: no view shows other events yet, so no redraw.
            Update::Event(event) => {
                self.engine_events += 1;
                tracing::trace!(total = self.engine_events, ?event, "engine event");
            }
            // The bridge checks the list's revision and reads it again
            // itself when something was missed.
            Update::Gap => {
                // Brief outages can be hidden. A new pipe always expires a take.
                self.voice_connection += 1;
                for pane in &self.panes {
                    pane.composer
                        .update(cx, |field, cx| field.abandon_dictation(cx));
                    pane.feed.update(cx, |feed, cx| feed.on_reconnected(cx));
                    pane.queue.update(cx, |queue, cx| queue.on_reconnected(cx));
                    pane.switches
                        .update(cx, |switches, cx| switches.on_reconnected(cx));
                }
                self.engine_gaps += 1;
                tracing::info!(
                    total = self.engine_gaps,
                    "reconnected; events may be missing"
                );
            }
            Update::Projects(projects) => {
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.set_projects(projects, cx));
            }
            Update::SummariesReload => {
                self.sidebar.update(cx, |sidebar, _| sidebar.begin_reload());
            }
            Update::SummaryPage(page) => {
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.apply_page(page, cx));
                self.sync_composer_state(window, cx);
                self.open_created(window, cx);
                self.open_handed_off(window, cx);
            }
            Update::Commands {
                request,
                session,
                list,
            } => {
                if let Some(pane) = self.pane_of_request(request) {
                    pane.composer.clone().update(cx, |composer, cx| {
                        composer.commands_arrived(request, &session, *list, window, cx);
                    });
                }
            }
            Update::Attachment {
                request,
                session,
                attachment,
            } => {
                if let Some(pane) = self.pane_of_request(request) {
                    pane.composer.clone().update(cx, |composer, cx| {
                        composer.upload_done(request, &session, Ok(attachment.id.clone()), cx);
                    });
                }
            }
            Update::RequestInput {
                request,
                session,
                input,
            } => {
                if let Some(pane) = self.pane_of_request(request) {
                    pane.requests.clone().update(cx, |requests, cx| {
                        requests.input_arrived(request, &session, *input, window, cx);
                    });
                }
            }
            Update::ActionDone { request, outcome } if ComposerView::owns(request) => {
                if let Some(pane) = self.pane_of_request(request) {
                    pane.composer.clone().update(cx, |composer, cx| {
                        composer.send_done(request, outcome, window, cx);
                    });
                }
            }
            Update::ActionDone { request, outcome } if RequestsView::owns(request) => {
                if let Some(pane) = self.pane_of_request(request) {
                    pane.requests.clone().update(cx, |requests, cx| {
                        requests.answer_done(request, outcome, window, cx);
                    });
                }
            }
            Update::ActionDone { request, outcome } => {
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.action_done(request, outcome, cx));
            }
        }
    }

    /// The link to the engine.
    pub(crate) fn link(&self) -> &LinkState {
        &self.link
    }

    /// The settings screen.
    pub fn settings(&self) -> &Entity<crate::settings_view::SettingsView> {
        &self.settings
    }

    /// Whether the link to the engine works.
    pub(crate) fn link_connected(&self) -> bool {
        matches!(self.link, LinkState::Connected { .. })
    }

    /// Redraws only when the visible state actually changes.
    fn set_link(&mut self, state: LinkState, cx: &mut Context<Self>) {
        if self.link != state {
            if !matches!(state, LinkState::Connected { .. }) {
                self.installed.update(cx, |page, cx| page.invalidate(cx));
            }
            self.link = state;
            cx.notify();
        }
    }
}
/// The dot colour for a link state: a session-state role, so the link and
/// the sessions speak one colour language.
pub fn link_color(tokens: &NavakTokens, link: &LinkState) -> Hsla {
    match link {
        LinkState::Connecting | LinkState::Reconnecting => tokens.session.working.icon,
        LinkState::Connected { .. } => tokens.signal.success,
        LinkState::Unavailable(_) => tokens.session.error.icon,
    }
}

/// The status bar text for a link state.
pub fn link_text(strings: &Strings, link: &LinkState) -> Cow<'static, str> {
    match link {
        LinkState::Connecting => Cow::Borrowed(strings.engine_connecting),
        LinkState::Reconnecting => Cow::Borrowed(strings.engine_reconnecting),
        LinkState::Connected { engine_version } if engine_version.is_empty() => {
            Cow::Borrowed(strings.engine_connected)
        }
        LinkState::Connected { engine_version } => {
            Cow::Owned(format!("{} · {engine_version}", strings.engine_connected))
        }
        LinkState::Unavailable(reason) => {
            let reason = match reason {
                UnavailableReason::NotRunning => strings.engine_not_running,
                UnavailableReason::Busy => strings.engine_busy,
                UnavailableReason::Incompatible => strings.engine_incompatible,
                UnavailableReason::ConnectionLost => strings.engine_connection_lost,
                UnavailableReason::LaunchFailed => strings.engine_launch_failed,
                UnavailableReason::Failed => strings.engine_failed,
            };
            Cow::Owned(format!("{}: {reason}", strings.engine_unavailable))
        }
    }
}

fn browser_stop_indicator(strings: &Strings, confirmed: usize, hosts: usize) -> impl IntoElement {
    let label = if hosts == 0 {
        SharedString::from(strings.browser_stop_no_hosts)
    } else {
        format!("{} {confirmed}/{hosts}", strings.browser_stop_confirmed).into()
    };
    div()
        .id("browser-stop-status")
        .role(gpui_kit::Role::Status)
        .aria_label(label.clone())
        .child(label)
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.preview_overlay_changed(cx);
        if let Some(bench) = &self.bench {
            bench.frame_begin(cx);
            if self.sidebar.read(cx).is_loaded() {
                bench.start(self.sidebar.clone(), window, cx);
            }
        }
        if let Some(select) = &self.select
            && self.sidebar.read(cx).is_loaded()
        {
            select.start(self.sidebar.clone(), window);
        }
        if let Some(search) = &self.search
            && self.sidebar.read(cx).is_loaded()
        {
            search.start(self.sidebar.clone(), window);
        }
        if let Some(act) = &self.act
            && self.sidebar.read(cx).is_loaded()
        {
            act.start(self.sidebar.clone(), window);
        }
        if let Some(palette) = self.palette.read(cx).probe().cloned()
            && self.sidebar.read(cx).is_loaded()
        {
            palette.start(cx.entity(), window);
        }
        if self.restore.waiting() {
            self.restore_layout(window, cx);
        }
        if self.sidebar.read(cx).is_loaded() && self.restore.done() {
            if let Some(probe) = &self.split_probe {
                probe.start(cx.entity(), window);
            }
            if let Some(bench) = &self.split_bench {
                bench.start(cx.entity(), window);
            }
        }
        if let Some(bench) = &self.split_bench {
            bench.frame_begin(cx);
        }
        if let Some(probe) = self.probe.take() {
            // Deferred effects run after the window update that renders,
            // paints and presents this frame has returned.
            cx.defer(move |cx| {
                println!(
                    "{}",
                    probe.report_line(Instant::now(), startup::unix_nanos())
                );
                cx.quit();
            });
        }
        if std::mem::take(&mut self.bridge_wanted) {
            // After the first frame, never before: the thread and the pipe
            // must not delay it.
            cx.defer_in(window, |this, window, cx| this.start_bridge(window, cx));
        }

        let tokens = *cx.tokens();
        // The cached panel is laid out from this style without running its
        // render, so it must match the panel's own root.
        let panel_style = StyleRefinement::default()
            .w(px_rems(crate::sidebar::row::panel_px(f32::from(
                window.viewport_size().width,
            ))))
            .h_full()
            .flex_shrink_0();
        let sidebar = self.sidebar.clone();
        let front = self.front();
        let keyed = crate::tasks_view::window_keys(&front.feed, &front.composer, v_flex());
        let panes = crate::split::view::render_panes(
            &self.layout,
            &self.panes,
            &mut self.dividers,
            self.strings,
            &tokens,
            cx.entity().downgrade(),
            window,
            cx,
        );
        // No session yet, or no engine before any list: the empty state
        // takes the session area.
        let panes = match self.welcome(cx) {
            Some(welcome) => self.welcome_view(welcome, window, cx),
            None => panes.into_any_element(),
        };
        let total_requests = self.front().requests.read(cx).model().total();
        let keyed = crate::side_panel::view::window_keys(&self.side_panel, keyed);
        let keyed = crate::changes_view::window_keys(&self.changes, keyed);
        let keyed = crate::files_view::window_keys(&self.files, keyed);
        let keyed = crate::terminal_view::window_keys(&self.terminal, keyed);
        let keyed = crate::outbox::view::window_keys(&self.outbox, keyed);
        let keyed = crate::schedule::view::window_keys(&self.schedule, keyed);
        let keyed = crate::history_search::view::window_keys(&self.history_search, keyed);
        let keyed = crate::limits::view::window_keys(&self.limits, keyed);
        let keyed = crate::rules::view::window_keys(&self.rules, keyed);
        let keyed = crate::knowledge::view::window_keys(&self.knowledge, keyed);
        let keyed = crate::replies::view::window_keys(&self.replies, keyed);
        let keyed = crate::compat::view::window_keys(&self.compat, keyed);
        let keyed = crate::settings_view::window_keys(&self.settings, keyed);
        crate::update::view::window_keys(&self.update, keyed)
            .on_action(cx.listener(Self::check_agents))
            .size_full()
            .key_context(WINDOW_CONTEXT)
            .track_focus(&self.focus_handle)
            // Keyboard commands of the panel work from anywhere in the window
            // and bring focus into it.
            .on_action(forward::<SelectNextSession>(&sidebar, Sidebar::select_next))
            .on_action(forward::<SelectPreviousSession>(
                &sidebar,
                Sidebar::select_previous,
            ))
            .on_action(forward::<SelectFirstSession>(
                &sidebar,
                Sidebar::select_first,
            ))
            .on_action(forward::<SelectLastSession>(&sidebar, Sidebar::select_last))
            .on_action(forward::<FocusSearch>(&sidebar, Sidebar::focus_search))
            .on_action(forward::<CollapseGroup>(&sidebar, Sidebar::collapse_group))
            .on_action(forward::<ExpandGroup>(&sidebar, Sidebar::expand_group))
            .on_action(forward::<NextWaitingSession>(
                &sidebar,
                Sidebar::next_waiting,
            ))
            .on_action(forward::<TogglePin>(&sidebar, Sidebar::toggle_pin))
            .on_action(forward::<ToggleArchive>(&sidebar, Sidebar::toggle_archive))
            .on_action(forward::<RenameSession>(&sidebar, Sidebar::rename_session))
            .on_action(forward::<ToggleGrouping>(
                &sidebar,
                Sidebar::toggle_grouping,
            ))
            .on_action(forward::<ToggleArchiveView>(
                &sidebar,
                Sidebar::toggle_archive_view,
            ))
            .on_action(forward::<ToggleHiddenFolders>(
                &sidebar,
                Sidebar::toggle_hidden_folders,
            ))
            .on_action(cx.listener(Self::focus_feed))
            .on_action(cx.listener(Self::focus_previous))
            .on_action(cx.listener(Self::focus_request))
            .on_action(cx.listener(Self::open_palette))
            .on_action(cx.listener(Self::start_new_session))
            .on_action(cx.listener(Self::show_keys))
            .on_action(cx.listener(Self::stop_browser))
            .on_action(cx.listener(Self::focus_status_bar))
            .on_action(cx.listener(Self::open_beside))
            .on_action(cx.listener(Self::focus_pane_1))
            .on_action(cx.listener(Self::focus_pane_2))
            .on_action(cx.listener(Self::focus_pane_3))
            .on_action(cx.listener(Self::focus_pane_4))
            .on_action(cx.listener(Self::close_pane_action))
            .on_action(cx.listener(Self::leave_split_action))
            .on_action(cx.listener(Self::swap_panes))
            .on_action(cx.listener(Self::hand_off))
            .on_action(cx.listener(Self::open_handoff_source))
            .bg(tokens.surface.canvas)
            .text_color(tokens.text.primary)
            .child(self.title_bar(&tokens, window, cx))
            .children(self.desktop_access_view(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(sidebar.cached(panel_style))
                    .child(panes)
                    .child(self.changes.clone())
                    .child(self.files.clone())
                    .child(self.terminal.clone())
                    .child(self.outbox.clone())
                    .child(self.schedule.clone())
                    .child(self.history_search.clone())
                    .child(self.limits.clone())
                    .child(self.rules.clone())
                    .child(self.knowledge.clone())
                    .child(self.replies.clone())
                    .children(
                        (self.side_panel_open(cx) || !self.another_panel_open(cx))
                            .then(|| self.side_panel.clone()),
                    ),
            )
            .child(
                // Focusable as the last stop of `F6`; the ring is drawn over
                // the bar so focus never moves its layout.
                div()
                    .relative()
                    .track_focus(&self.status_focus)
                    .key_context(STATUS_CONTEXT)
                    .child(
                        {
                            let bar = status_bar(&tokens).left(link_indicator(
                                self.strings,
                                &tokens,
                                &self.link,
                            ));
                            if let Some(state) = self.browser_stop.as_ref().filter(|s| s.stopped) {
                                bar.left(browser_stop_indicator(
                                    self.strings,
                                    state.confirmed,
                                    state.hosts,
                                ))
                            } else {
                                bar
                            }
                        }
                        .right(self.update.read(cx).mark(&tokens))
                        .right(pending_requests(self.strings, &tokens, total_requests))
                        .right(crate::outbox::view::status_mark(
                            self.strings,
                            &tokens,
                            &self.outbox,
                            cx,
                        ))
                        .right(crate::side_panel::view::mcp_status(
                            self.strings,
                            &tokens,
                            self.side_panel.read(cx),
                        ))
                        .right(crate::limits::view::status_mark(
                            self.strings,
                            &tokens,
                            &self.limits,
                            cx,
                        )),
                    )
                    .children(self.status_focus.is_focused(window).then(|| {
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .border_2()
                            .border_color(tokens.border.focus)
                    })),
            )
            .child(self.handoff.clone())
            .child(self.palette.clone())
            .child(self.settings.clone())
    }
}

impl MainWindow {
    /// The window's title bar: the open session and the panel toggles.
    fn title_bar(
        &self,
        tokens: &NavakTokens,
        window: &Window,
        cx: &gpui_kit::App,
    ) -> gpui_kit::AnyElement {
        use crate::ui::title_bar::{TitleBarModel, Toggle, header_plan, heading_of, title_bar};
        use gpui_kit::component::IconName;
        let s = &self.strings.title_bar;
        let toggles = vec![
            Toggle {
                id: "toggle-files",
                icon: IconName::FileText,
                label: s.files,
                on: self.files.read(cx).tree().is_open(),
                action: Box::new(crate::files_view::ShowFiles),
            },
            Toggle {
                id: "toggle-terminal",
                icon: IconName::PanelBottom,
                label: s.terminal,
                on: self.terminal.read(cx).model().is_open(),
                action: Box::new(crate::terminal_view::ShowTerminal),
            },
            Toggle {
                id: "toggle-side-panel",
                icon: IconName::PanelRight,
                label: s.side_panel,
                on: self.side_panel_open(cx),
                action: Box::new(crate::side_panel::view::TogglePanel),
            },
        ];
        let feed = self.front().feed.read(cx);
        title_bar(
            tokens,
            TitleBarModel {
                app_name: self.strings.app_name,
                list_width: px_rems(crate::sidebar::row::panel_px(f32::from(
                    window.viewport_size().width,
                ))),
                heading: heading_of(feed.session_header()),
                details: header_plan(self.panes.len())
                    .bar_details
                    .then(|| feed.header_details(tokens))
                    .flatten(),
                toggles,
                strings: s,
                live: true,
            },
            window,
            cx,
        )
    }
}

/// A region of the window that `F6` and `Shift+F6` move focus between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    /// The session panel.
    Panel,
    /// The feed.
    Feed,
    /// The message field.
    Field,
    /// The right-hand panel, while open.
    SidePanel,
    /// The status bar.
    Status,
}

/// The region after (`forward`) or before `region`: panel, feed, field,
/// the right-hand panel (only while `side_open`), the status bar, round.
pub fn next_region(region: Region, forward: bool, side_open: bool) -> Region {
    let ring: &[Region] = if side_open {
        &[
            Region::Panel,
            Region::Feed,
            Region::Field,
            Region::SidePanel,
            Region::Status,
        ]
    } else {
        &[Region::Panel, Region::Feed, Region::Field, Region::Status]
    };
    // A closed right-hand panel that still holds focus counts as the field
    // before it.
    let at = ring
        .iter()
        .position(|r| *r == region)
        .unwrap_or_else(|| ring.iter().position(|r| *r == Region::Field).unwrap_or(0));
    let len = ring.len();
    let next = if forward {
        (at + 1) % len
    } else {
        (at + len - 1) % len
    };
    ring[next]
}

/// An action handler on the window that runs `handler` on the panel.
fn forward<A: gpui_kit::Action>(
    sidebar: &Entity<Sidebar>,
    handler: fn(&mut Sidebar, &A, &mut Window, &mut Context<Sidebar>),
) -> impl Fn(&A, &mut Window, &mut gpui_kit::App) + 'static {
    let sidebar = sidebar.clone();
    move |action, window, cx| {
        sidebar.update(cx, |sidebar, cx| handler(sidebar, action, window, cx));
    }
}

/// The window title bar in Navak's roles.
pub fn title_bar(tokens: &NavakTokens, title: &'static str) -> TitleBar {
    TitleBar::new()
        .bg(tokens.surface.app)
        .border_color(tokens.border.hairline)
        .child(
            div()
                .text_role(tokens.font.body)
                .text_color(tokens.text.secondary)
                .child(title),
        )
}

/// How many requests of agents wait for the user, for the status bar;
/// nothing when none do.
pub fn pending_requests(strings: &Strings, tokens: &NavakTokens, total: usize) -> impl IntoElement {
    let counter = div();
    if total == 0 {
        return counter;
    }
    counter
        .text_color(tokens.attention.text)
        .child(strings.requests.pending.replace("{n}", &total.to_string()))
}

/// The status bar frame in Navak's roles, without content.
///
/// Height and insets come from the density, not from the library's rem
/// padding, so the bar matches Navak's rows.
pub fn status_bar(tokens: &NavakTokens) -> StatusBar {
    StatusBar::new()
        .h(tokens.size.status_bar)
        .py_0()
        .px(tokens.space.md)
        .gap(tokens.space.md)
        .bg(tokens.surface.app)
        .border_color(tokens.border.hairline)
        .text_role(tokens.font.caption)
        .tabular_figures()
        .text_color(tokens.text.secondary)
}

/// The state of the link to the engine: a dot and its text.
///
/// The text carries the state; the dot only repeats it, so nothing depends
/// on colour alone.
pub fn link_indicator(
    strings: &Strings,
    tokens: &NavakTokens,
    link: &LinkState,
) -> impl IntoElement {
    h_flex()
        .gap(tokens.space.sm)
        .items_center()
        .child(
            div()
                .flex_shrink_0()
                .size(tokens.size.status_dot)
                .rounded(tokens.radius.full)
                .bg(link_color(tokens, link)),
        )
        .child(link_text(strings, link))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[test]
    fn every_state_has_a_text_in_both_languages() {
        let states = [
            LinkState::Connecting,
            LinkState::Reconnecting,
            LinkState::Connected {
                engine_version: "0.1.0".to_owned(),
            },
            LinkState::Unavailable(UnavailableReason::NotRunning),
            LinkState::Unavailable(UnavailableReason::Busy),
            LinkState::Unavailable(UnavailableReason::Incompatible),
            LinkState::Unavailable(UnavailableReason::ConnectionLost),
            LinkState::Unavailable(UnavailableReason::LaunchFailed),
            LinkState::Unavailable(UnavailableReason::Failed),
        ];
        for language in [Language::English, Language::Russian] {
            let strings = language.strings();
            for state in &states {
                assert!(!link_text(strings, state).is_empty(), "{state:?}");
            }
        }
    }

    #[test]
    fn connected_text_names_the_engine_version() {
        let strings = Language::English.strings();
        let text = link_text(
            strings,
            &LinkState::Connected {
                engine_version: "0.4.2".to_owned(),
            },
        );
        assert!(text.contains("0.4.2"));
        assert!(text.starts_with(strings.engine_connected));
    }

    #[test]
    fn link_dot_takes_its_colour_from_state_roles() {
        let themes = match theme::embedded_themes() {
            Ok(themes) => themes,
            Err(error) => panic!("{error}"),
        };
        for tokens in [themes.dark.tokens, themes.light.tokens] {
            assert_eq!(
                link_color(&tokens, &LinkState::Reconnecting),
                tokens.session.working.icon
            );
            assert_eq!(
                link_color(
                    &tokens,
                    &LinkState::Connected {
                        engine_version: String::new()
                    }
                ),
                tokens.signal.success
            );
            assert_eq!(
                link_color(&tokens, &LinkState::Unavailable(UnavailableReason::Busy)),
                tokens.session.error.icon
            );
        }
    }

    #[test]
    fn f6_goes_round_the_regions_and_shift_f6_back() {
        for (side, want) in [
            (
                false,
                vec![Region::Feed, Region::Field, Region::Status, Region::Panel],
            ),
            (
                true,
                vec![
                    Region::Feed,
                    Region::Field,
                    Region::SidePanel,
                    Region::Status,
                    Region::Panel,
                ],
            ),
        ] {
            let mut region = Region::Panel;
            let mut seen = Vec::new();
            for _ in 0..want.len() {
                region = next_region(region, true, side);
                seen.push(region);
            }
            assert_eq!(seen, want, "side panel open: {side}");
            for region in want {
                assert_eq!(
                    next_region(next_region(region, true, side), false, side),
                    region
                );
            }
            // Feed and field are next to each other both ways.
            assert_eq!(next_region(Region::Feed, true, side), Region::Field);
            assert_eq!(next_region(Region::Field, false, side), Region::Feed);
        }
        // The right-hand panel closed under focus: the ring goes on after
        // the field.
        assert_eq!(next_region(Region::SidePanel, true, false), Region::Status);
    }

    #[test]
    fn unavailable_text_carries_the_reason() {
        let strings = Language::Russian.strings();
        let text = link_text(
            strings,
            &LinkState::Unavailable(UnavailableReason::NotRunning),
        );
        assert!(text.starts_with(strings.engine_unavailable));
        assert!(text.contains(strings.engine_not_running));
    }
}
