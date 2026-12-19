//! The overview as GPUI draws it: two floating cards in a wide window, a
//! floating rail of icons in a narrow one. Rows and cells open the panels
//! that show the whole of what they sum up.

use gpui_kit::assets::IconName as I;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Div, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Rems, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, relative, rems,
};
use navak_core::model::{AgentKind, SessionId};

use super::context::{self, CATEGORIES, SessionContext};
use super::palette::{
    CAPTION_H, CARD_W, EDGE, FILE_H, GAP, LEGEND_H, NESTED, PAD_X, Palette, RADIUS, RAIL_W, ROW_H,
    TOP,
};
use super::strings::CardStrings;
use super::{
    ChangesState, FAILED_SHOWN, FILES_SHOWN, Nudge, Placement, RAIL, RailItem, down_servers,
    limit_lines, limit_warns, outbox_shown, placement,
};
use crate::changes_view::ChangesView;
use crate::feed_view::FeedView;
use crate::limits::view::LimitsPanel;
use crate::outbox::view::OutboxView;
use crate::side_panel::Tab;
use crate::side_panel::view::{SidePanelView, now_ms};
use crate::theme::metrics::REFERENCE_REM_PX;
use crate::theme::{ActiveTokens as _, mono_font};

/// The panels the cards open and read.
pub struct CardLinks {
    /// The changes panel.
    pub changes: Entity<ChangesView>,
    /// The outbox.
    pub outbox: Entity<OutboxView>,
    /// The limits.
    pub limits: Entity<LimitsPanel>,
}

/// What the cards keep beside their model: the links, the feed in front
/// and the context worked out from it.
#[derive(Default)]
pub struct CardsHost {
    pub(crate) links: Option<CardLinks>,
    pub(crate) feed: Option<Entity<FeedView>>,
    context: Option<CachedContext>,
    watches: Vec<Subscription>,
    feed_watch: Option<Subscription>,
    later: Option<gpui_kit::Task<()>>,
}

struct CachedContext {
    session: SessionId,
    items: usize,
    subscription: Option<AgentKind>,
    value: Option<SessionContext>,
}

/// Logical pixels as rems, for the fractional sizes of the cards.
fn r(px: f32) -> Rems {
    rems(px / REFERENCE_REM_PX)
}

fn icon(name: I, size: f32, color: Hsla) -> Icon {
    Icon::new(name).size(r(size)).text_color(color)
}

fn text(s: impl Into<SharedString>, color: Hsla, size: f32) -> Div {
    div()
        .text_color(color)
        .text_size(r(size))
        .line_height(r(19.))
        .child(s.into())
}

fn divider(p: &Palette) -> Div {
    div().flex_none().h(r(1.)).w_full().bg(p.line)
}

/// "84 тыс." of tokens.
fn thousands(s: &CardStrings, tokens: u64) -> String {
    let n = tokens.saturating_add(500) / 1000;
    s.thousands.replace("{n}", &crate::i18n::group_digits(n))
}

impl SidePanelView {
    /// Gives the cards the panels they open and read, and the feed in
    /// front. Their changes redraw the overview.
    pub fn link_cards(&mut self, links: CardLinks, feed: Entity<FeedView>, cx: &mut Context<Self>) {
        self.cards_host.watches = vec![
            cx.observe(&links.outbox, |this, _, cx| this.redraw_overview(cx)),
            cx.observe(&links.limits, |this, _, cx| this.redraw_overview(cx)),
        ];
        self.cards_host.links = Some(links);
        self.follow_feed(feed, cx);
    }

    /// The pane in front changed: the cards follow its feed and session.
    pub fn follow_feed(&mut self, feed: Entity<FeedView>, cx: &mut Context<Self>) {
        if self.cards_host.feed.as_ref() == Some(&feed) {
            return;
        }
        // A stream piece notifies the feed often; the overview redraws only
        // when a finished item came or the session changed.
        self.cards_host.feed_watch = Some(cx.observe(&feed, |this, feed, cx| {
            let (session, items) = feed_key(&feed, cx);
            let seen = this
                .cards_host
                .context
                .as_ref()
                .map(|cached| (&cached.session, cached.items));
            if seen != session.as_ref().map(|id| (id, items)) {
                this.redraw_overview(cx);
            }
        }));
        self.cards_host.feed = Some(feed);
        self.sync_cards_session(cx);
        cx.notify();
    }

    fn redraw_overview(&mut self, cx: &mut Context<Self>) {
        if self.host.shown().is_none() {
            cx.notify();
        }
    }

    /// Reads the diff of the session the feed in front shows, when it
    /// changed.
    fn sync_cards_session(&mut self, cx: &mut Context<Self>) {
        let session = self
            .cards_host
            .feed
            .as_ref()
            .and_then(|feed| feed.read(cx).model().session().cloned());
        if self.cards.session() == session.as_ref() {
            return;
        }
        let asks = self.cards.follow(session, now_ms());
        self.emit_cards(asks, cx);
    }

    pub(crate) fn emit_cards(
        &mut self,
        asks: Vec<crate::engine::PanelRequest>,
        cx: &mut Context<Self>,
    ) {
        for ask in asks {
            cx.emit(super::super::view::PanelCommand(ask));
        }
    }

    /// A session's summary changed: its diff may have.
    pub fn cards_summary_changed(&mut self, session: &SessionId, cx: &mut Context<Self>) {
        match self.cards.nudge(session, now_ms()) {
            Nudge::Read(asks) => self.emit_cards(asks, cx),
            Nudge::Later(wait) => {
                let wait = std::time::Duration::from_millis(u64::try_from(wait).unwrap_or(0));
                self.cards_host.later = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |this, cx| {
                        let asks = this.cards.catch_up(now_ms());
                        this.emit_cards(asks, cx);
                    });
                }));
            }
            Nudge::Nothing => {}
        }
    }

    /// The context of the feed in front, worked out again only when the
    /// feed has new items or another session.
    fn context_use(&mut self, cx: &App) -> Option<SessionContext> {
        let feed = self.cards_host.feed.as_ref()?;
        let (session, items) = feed_key(feed, cx);
        let session = session?;
        let summary = self.sidebar.read(cx).summary_of(&session)?;
        let subscription = summary.provider.is_none().then_some(summary.agent);
        if let Some(cached) = &self.cards_host.context
            && cached.session == session
            && cached.items == items
            && cached.subscription == subscription
        {
            return cached.value.clone();
        }
        let value = context::for_session(feed.read(cx).model().feed().items(), subscription);
        self.cards_host.context = Some(CachedContext {
            session,
            items,
            subscription,
            value: value.clone(),
        });
        value
    }

    /// The overview, drawn while the panel is closed.
    pub(crate) fn render_overview(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.cards.session()
            != self
                .cards_host
                .feed
                .as_ref()
                .and_then(|feed| feed.read(cx).model().session())
        {
            cx.defer_in(window, |this, _, cx| this.sync_cards_session(cx));
        }
        let t = *cx.tokens();
        let p = Palette::of(&t);
        let width = f32::from(window.viewport_size().width);
        let data = Overview::gather(self, cx);
        let body = match placement(width) {
            Placement::Cards => self.cards_column(&p, &data, cx).into_any_element(),
            Placement::Rail => self.rail(&p, &data, cx).into_any_element(),
        };
        div()
            .id("side-overview")
            .aria_label(self.strings.panels.cards.label)
            .flex_none()
            .h_full()
            .pt(r(TOP))
            .pr(r(EDGE))
            .font_family(crate::theme::ui_font())
            .child(body)
            .into_any_element()
    }
}

fn feed_key(feed: &Entity<FeedView>, cx: &App) -> (Option<SessionId>, usize) {
    let model = feed.read(cx).model();
    (model.session().cloned(), model.feed().items().len())
}

/// Everything the overview shows, read once per frame.
struct Overview {
    project: Option<(SharedString, Option<String>)>,
    changes: ChangesState,
    context: Option<SessionContext>,
    outbox: Vec<(String, String, I)>,
    outbox_count: (usize, bool),
    mcp: Option<(usize, usize)>,
    down: Vec<super::DownServer>,
    limits: Vec<(String, Option<u8>, String, bool)>,
}

impl Overview {
    fn gather(view: &mut SidePanelView, cx: &App) -> Self {
        let strings = view.strings;
        let context = view.context_use(cx);
        let project = view.cards.session().and_then(|id| {
            let sidebar = view.sidebar.read(cx);
            let summary = sidebar.summary_of(id)?;
            Some((
                sidebar.project_name(summary.project_id),
                sidebar.folder_of(id).map(str::to_owned),
            ))
        });
        let (mut outbox, mut outbox_count) = (Vec::new(), (0, false));
        let mut limits = Vec::new();
        if let Some(links) = &view.cards_host.links {
            let model = links.outbox.read(cx).model();
            outbox_count = model.waiting_count();
            outbox = outbox_shown(model.pending())
                .into_iter()
                .map(|entry| {
                    let kind = crate::outbox::view::kind_label(&strings.outbox, entry);
                    let detail = crate::outbox::view::row_detail(entry);
                    let class = entry.class.to_ascii_lowercase();
                    let server = entry
                        .mcp
                        .as_ref()
                        .map(|call| call.server.to_ascii_lowercase());
                    let mark = if server.as_deref() == Some("github") || class.contains("pull") {
                        I::Github
                    } else if class.contains("git") {
                        I::GitBranch
                    } else if entry.mcp.is_some() {
                        I::Network
                    } else {
                        I::Inbox
                    };
                    (kind, detail, mark)
                })
                .collect();
            let now = crate::limits::view::now_ms();
            let s = &strings.limits;
            let account = view
                .cards_host
                .feed
                .as_ref()
                .and_then(|feed| feed.read(cx).model().session())
                .and_then(|id| view.sidebar.read(cx).summary_of(id))
                .and_then(|s| {
                    links
                        .limits
                        .read(cx)
                        .model()
                        .session_row(s.agent, s.provider.as_ref(), now)
                });
            limits = limit_lines(account)
                .into_iter()
                .map(|line| {
                    let name = crate::limits::words::window_name(s, &line.window);
                    let percent = line.row.used.map(crate::limits::percent);
                    let left = if !line.row.current {
                        strings.panels.cards.limit_reset.to_owned()
                    } else {
                        line.row
                            .resets_at
                            .map(|at| crate::limits::words::span(s, at.saturating_sub(now)))
                            .unwrap_or_else(|| "—".to_owned())
                    };
                    (name, percent, left, limit_warns(&line.row))
                })
                .collect();
        }
        Self {
            project,
            changes: view.cards.changes().clone(),
            context,
            outbox,
            outbox_count,
            mcp: view.mcp.summary(),
            down: down_servers(view.mcp.servers()),
            limits,
        }
    }

    fn changes_totals(&self) -> Option<(u32, u32, usize)> {
        match &self.changes {
            ChangesState::Ready(summary) => {
                let (a, r) = summary.totals();
                Some((a, r, summary.files.len()))
            }
            _ => None,
        }
    }
}

/// What a press on a row or a cell opens.
#[derive(Clone, Copy)]
enum Opens {
    Changes,
    Outbox,
    Mcp,
    Limits,
}

impl SidePanelView {
    fn open_from_overview(&mut self, what: Opens, window: &mut Window, cx: &mut Context<Self>) {
        let Some(links) = &self.cards_host.links else {
            return;
        };
        match what {
            Opens::Changes => {
                let changes = links.changes.clone();
                changes.update(cx, |changes, cx| {
                    changes.show(crate::changes::Tab::Diff, window, cx);
                });
            }
            Opens::Outbox => {
                let outbox = links.outbox.clone();
                outbox.update(cx, |outbox, cx| outbox.show(window, cx));
            }
            Opens::Limits => {
                let limits = links.limits.clone();
                limits.update(cx, |limits, cx| limits.show(window, cx));
            }
            Opens::Mcp => self.show(Tab::Mcp, window, cx),
        }
    }

    fn press(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        what: Opens,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        let view = cx.entity();
        let hover = p.hover;
        div()
            .id(id)
            .cursor_pointer()
            .hover(move |row| row.bg(hover))
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.open_from_overview(what, window, cx));
            })
    }

    fn card(p: &Palette) -> Div {
        v_flex()
            .w(r(CARD_W))
            .py(r(6.))
            .rounded(r(RADIUS))
            .border_1()
            .border_color(p.line_strong)
            .bg(p.side)
            .overflow_hidden()
            .shadow(p.shadow())
    }

    fn counts(p: &Palette, added: u32, removed: u32) -> Div {
        h_flex()
            .flex_none()
            .gap(r(6.))
            .font_family(mono_font())
            .child(text(format!("+{added}"), p.green, 11.5))
            .child(text(format!("−{removed}"), p.red, 11.5))
    }

    fn cards_column(
        &self,
        p: &Palette,
        d: &Overview,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        // A short window scrolls the cards rather than cutting the limits.
        v_flex()
            .id("overview-cards")
            .h_full()
            .overflow_y_scroll()
            .pb(r(GAP))
            .w(r(CARD_W))
            .gap(r(GAP))
            .child(self.session_card(p, d, cx).flex_none())
            .child(self.services_card(p, d, cx).flex_none())
    }

    fn session_card(&self, p: &Palette, d: &Overview, cx: &mut Context<Self>) -> Div {
        let s = &self.strings.panels.cards;
        let (name, path) = match &d.project {
            Some((name, path)) => (name.clone(), path.clone()),
            None => (s.no_project.into(), None),
        };
        let folder = path.clone();
        let open = div()
            .id("overview-open-folder")
            .flex_none()
            .size(r(24.))
            .rounded(r(7.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover({
                let hover = p.hover;
                move |b| b.bg(hover)
            })
            .tooltip({
                let tip = s.open_folder;
                move |window, cx| Tooltip::new(tip).build(window, cx)
            })
            .on_click(move |_, _, cx| {
                if let Some(folder) = &folder {
                    cx.open_with_system(std::path::Path::new(folder));
                }
            })
            .child(icon(I::ExternalLink, 14., p.muted));
        let project = v_flex()
            .child(
                h_flex()
                    .h(r(ROW_H))
                    .pl(r(PAD_X))
                    .pr(r(9.))
                    .gap(r(10.))
                    .child(icon(I::Folder, 15., p.muted))
                    .child(text(name, p.text, 13.5).flex_1().min_w_0().truncate())
                    .when(path.is_some(), |row| row.child(open)),
            )
            .when_some(path, |col, path| {
                col.child(
                    text(path, p.muted, 12.)
                        .pl(r(NESTED))
                        .pr(r(PAD_X))
                        .mt(r(-6.))
                        .pb(r(6.))
                        .truncate(),
                )
            });

        // Changes.
        let mut changes = v_flex();
        let head = self
            .press("overview-changes", Opens::Changes, p, cx)
            .h(r(ROW_H))
            .px(r(PAD_X))
            .flex()
            .items_center()
            .gap(r(10.))
            .child(icon(I::FileText, 15., p.muted))
            .child(text(s.changes, p.text, 13.5).flex_1().min_w_0().truncate());
        match &d.changes {
            ChangesState::Ready(summary) if !summary.files.is_empty() => {
                let (added, removed) = summary.totals();
                changes = changes.child(head.child(Self::counts(p, added, removed)));
                let mut files = v_flex().pb(r(4.));
                // One file past the limit takes the row its "more" line would.
                let shown = if summary.files.len() == FILES_SHOWN + 1 {
                    FILES_SHOWN + 1
                } else {
                    FILES_SHOWN
                };
                for (n, file) in summary.files.iter().take(shown).enumerate() {
                    files = files.child(
                        self.press(("overview-file", n), Opens::Changes, p, cx)
                            .h(r(FILE_H))
                            .pl(r(NESTED))
                            .pr(r(PAD_X))
                            .flex()
                            .items_center()
                            .gap(r(8.))
                            .child(
                                text(file.path.clone(), p.text2, 12.5)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate(),
                            )
                            .child(Self::counts(p, file.added, file.removed)),
                    );
                }
                let more = summary.files.len().saturating_sub(shown);
                if more > 0 {
                    files = files.child(h_flex().h(r(FILE_H)).pl(r(NESTED)).child(text(
                        s.more_files.replace("{n}", &more.to_string()),
                        p.muted,
                        12.,
                    )));
                }
                changes = changes.child(files);
            }
            state => {
                let note = match state {
                    ChangesState::Ready(_) => s.no_changes,
                    ChangesState::Unknown if d.project.is_some() => s.reading,
                    ChangesState::Unknown => "",
                    ChangesState::Failed(_) => s.changes_failed,
                };
                changes = changes.child(head.child(text(note, p.muted, 12.).flex_none()));
            }
        }

        // Context.
        let context = match &d.context {
            Some(SessionContext::Window(ctx)) => {
                let mut bar = h_flex().h_full().w_full().gap(r(2.)).overflow_hidden();
                let mut legend = v_flex().pt(r(2.));
                for share in &ctx.shares {
                    let index = CATEGORIES
                        .iter()
                        .position(|c| *c == share.category)
                        .unwrap_or_default();
                    let shade = p.segment(index);
                    bar = bar.child(
                        div()
                            .h_full()
                            .w(relative(f32::from(share.percent) / 100.))
                            .bg(shade),
                    );
                    legend = legend.child(
                        h_flex()
                            .h(r(LEGEND_H))
                            .gap(r(9.))
                            .child(div().flex_none().size(r(8.)).rounded(r(2.)).bg(shade))
                            .child(
                                text(s.categories[index], p.text2, 12.5)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate(),
                            )
                            .child(text(format!("{} %", share.percent), p.muted, 12.)),
                    );
                }
                let used = f32::from(ctx.percent()) / 100.;
                v_flex()
                    .id("overview-context")
                    .px(r(PAD_X))
                    .pt(r(10.))
                    .pb(r(6.))
                    .gap(r(8.))
                    .tooltip({
                        let tip: SharedString = s.context_estimate.into();
                        move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .child(
                        h_flex()
                            .gap(r(8.))
                            .child(
                                text(
                                    s.context.replace("{percent}", &ctx.percent().to_string()),
                                    p.muted,
                                    12.,
                                )
                                .flex_1(),
                            )
                            .child(text(
                                s.context_of
                                    .replace("{used}", &thousands(s, ctx.used))
                                    .replace("{window}", &thousands(s, ctx.window)),
                                p.muted,
                                12.,
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(r(6.))
                            .rounded(r(3.))
                            .overflow_hidden()
                            .bg(p.line)
                            .child(div().h_full().w(relative(used.max(0.01))).child(bar)),
                    )
                    .child(legend)
                    .into_any_element()
            }
            value => h_flex()
                .h(r(CAPTION_H + 4.))
                .px(r(PAD_X))
                .child(
                    text(
                        match value {
                            Some(SessionContext::Tokens(n)) => s
                                .context_tokens
                                .replace("{n}", &crate::i18n::group_digits(*n)),
                            _ => s.context_unknown.to_owned(),
                        },
                        p.muted,
                        12.,
                    )
                    .truncate(),
                )
                .into_any_element(),
        };

        Self::card(p)
            .child(project)
            .child(changes)
            .child(divider(p))
            .child(context)
    }

    fn services_card(&self, p: &Palette, d: &Overview, cx: &mut Context<Self>) -> Div {
        let s = &self.strings.panels.cards;

        // Outbox.
        let (count, more) = d.outbox_count;
        let waiting = if count == 0 && !more {
            text(s.outbox_empty, p.muted, 12.)
        } else {
            let n = if more {
                format!("{count}+")
            } else {
                count.to_string()
            };
            text(s.outbox_waiting.replace("{n}", &n), p.amber, 12.)
        };
        let mut outbox = v_flex().child(
            self.press("overview-outbox", Opens::Outbox, p, cx)
                .h(r(CAPTION_H))
                .px(r(PAD_X))
                .flex()
                .items_center()
                .gap(r(8.))
                .child(text(s.outbox, p.muted, 12.).flex_1())
                .child(waiting.flex_none()),
        );
        for (n, (kind, detail, mark)) in d.outbox.iter().enumerate() {
            outbox = outbox.child(
                self.press(("overview-outbox-entry", n), Opens::Outbox, p, cx)
                    .px(r(PAD_X))
                    .py(r(5.))
                    .flex()
                    .items_start()
                    .gap(r(10.))
                    .child(div().pt(r(2.)).child(icon(*mark, 15., p.muted)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(text(kind.clone(), p.text, 13.).truncate())
                            .child(text(detail.clone(), p.muted, 12.).truncate()),
                    )
                    .child(div().pt(r(2.)).child(icon(I::ChevronRight, 14., p.faint))),
            );
        }
        let rest = count.saturating_sub(d.outbox.len());
        if rest > 0 {
            outbox = outbox.child(h_flex().h(r(FILE_H)).pl(r(NESTED)).child(text(
                s.outbox_more.replace("{n}", &rest.to_string()),
                p.muted,
                12.,
            )));
        }

        // MCP.
        let mcp_figure = match d.mcp {
            Some((ok, total)) => text(
                s.mcp_count
                    .replace("{ok}", &ok.to_string())
                    .replace("{n}", &total.to_string()),
                if ok < total { p.red } else { p.text2 },
                12.5,
            ),
            None => text(s.mcp_unknown, p.muted, 12.5),
        };
        let mut mcp = v_flex().child(
            self.press("overview-mcp", Opens::Mcp, p, cx)
                .h(r(ROW_H))
                .px(r(PAD_X))
                .flex()
                .items_center()
                .gap(r(10.))
                .child(icon(I::Network, 15., p.muted))
                .child(text(s.mcp, p.text, 13.5).flex_1().min_w_0().truncate())
                .child(mcp_figure.flex_none()),
        );
        for (n, server) in d.down.iter().take(FAILED_SHOWN).enumerate() {
            let line = down_line(s, server);
            let (mark, color) = if server.failed {
                (I::CircleX, p.red)
            } else {
                (I::RefreshCw, p.amber)
            };
            mcp = mcp.child(
                self.press(("overview-mcp-down", n), Opens::Mcp, p, cx)
                    .pl(r(NESTED))
                    .pr(r(PAD_X))
                    .h(r(FILE_H))
                    .flex()
                    .items_center()
                    .gap(r(6.))
                    .tooltip({
                        let tip: SharedString = line.clone().into();
                        move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .child(icon(mark, 12., color))
                    .child(text(line, color, 12.).flex_1().min_w_0().truncate()),
            );
        }
        let hidden = d.down.len().saturating_sub(FAILED_SHOWN);
        if hidden > 0 {
            mcp = mcp.child(h_flex().h(r(FILE_H)).pl(r(NESTED)).child(text(
                s.mcp_more_down.replace("{n}", &hidden.to_string()),
                p.muted,
                12.,
            )));
        }
        if !d.down.is_empty() {
            mcp = mcp.pb(r(4.));
        }

        // Limits.
        let mut limits = v_flex().child(
            self.press("overview-limits", Opens::Limits, p, cx)
                .h(r(CAPTION_H))
                .px(r(PAD_X))
                .flex()
                .items_center()
                .child(text(s.limits, p.muted, 12.).flex_1()),
        );
        if d.limits.is_empty() {
            limits = limits.child(h_flex().px(r(PAD_X)).pb(r(8.)).child(text(
                s.limits_empty,
                p.muted,
                12.,
            )));
        } else {
            let mut rows = v_flex().px(r(PAD_X)).pt(r(2.)).pb(r(8.)).gap(r(12.));
            for (n, (name, percent, left, warns)) in d.limits.iter().enumerate() {
                let figure = match percent {
                    Some(percent) => s
                        .limit_line
                        .replace("{percent}", &percent.to_string())
                        .replace("{left}", left),
                    None => s.limit_unknown.replace("{left}", left),
                };
                let fill = if *warns { p.amber } else { p.text2 };
                rows = rows.child(
                    v_flex()
                        .id(("overview-limit", n))
                        .cursor_pointer()
                        .gap(r(5.))
                        .on_click({
                            let view = cx.entity();
                            move |_, window, cx| {
                                view.update(cx, |this, cx| {
                                    this.open_from_overview(Opens::Limits, window, cx);
                                });
                            }
                        })
                        .child(
                            h_flex()
                                .gap(r(8.))
                                .child(
                                    text(name.clone(), p.text, 13.)
                                        .flex_1()
                                        .min_w_0()
                                        .truncate(),
                                )
                                .child(
                                    text(figure, if *warns { p.amber } else { p.muted }, 12.)
                                        .flex_none(),
                                ),
                        )
                        .child(
                            div().w_full().h(r(4.)).rounded(r(2.)).bg(p.line).child(
                                div()
                                    .h_full()
                                    .rounded(r(2.))
                                    .w(relative(f32::from(percent.unwrap_or(0)) / 100.))
                                    .bg(fill),
                            ),
                        ),
                );
            }
            limits = limits.child(rows);
        }

        Self::card(p)
            .child(outbox)
            .child(div().h(r(4.)))
            .child(divider(p))
            .child(mcp)
            .child(divider(p))
            .child(limits)
    }

    /// The cards folded into a column of icons with one figure each; a
    /// tooltip says it in words, a press opens the panel.
    fn rail(&self, p: &Palette, d: &Overview, cx: &mut Context<Self>) -> Div {
        let s = &self.strings.panels.cards;
        let mut column = v_flex()
            .w(r(RAIL_W))
            .py(r(6.))
            .gap(r(2.))
            .items_center()
            .rounded(r(RADIUS))
            .border_1()
            .border_color(p.line_strong)
            .bg(p.side)
            .shadow(p.shadow());
        for item in RAIL {
            let cell = rail_cell(s, p, d, item);
            let opens = match item {
                RailItem::Changes => Some(Opens::Changes),
                RailItem::Context => None,
                RailItem::Outbox => Some(Opens::Outbox),
                RailItem::Mcp => Some(Opens::Mcp),
                RailItem::Limits => Some(Opens::Limits),
            };
            let tip: SharedString = cell.tip.into();
            let mut mark = div().relative().child(icon(cell.icon, 16., p.text2));
            if cell.alert {
                mark = mark.child(
                    div()
                        .absolute()
                        .top(r(-2.))
                        .right(r(-3.))
                        .size(r(7.))
                        .rounded_full()
                        .border_1()
                        .border_color(p.side)
                        .bg(p.red),
                );
            }
            let body = v_flex()
                .w(r(44.))
                .py(r(7.))
                .gap(r(3.))
                .items_center()
                .rounded(r(10.))
                .child(mark)
                .child(
                    div()
                        .text_color(cell.color)
                        .text_size(r(10.5))
                        .line_height(r(13.))
                        .when(cell.strong, |figure| {
                            figure.font_weight(crate::theme::fonts::EMPHASIS)
                        })
                        .child(cell.figure),
                );
            let cell_el = match opens {
                Some(what) => self
                    .press(("overview-rail", item as usize), what, p, cx)
                    .rounded(r(10.))
                    .child(body),
                None => div()
                    .id(("overview-rail", item as usize))
                    .rounded(r(10.))
                    .child(body),
            }
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx));
            column = column.child(cell_el);
            if item == RailItem::Context {
                column = column.child(div().w(r(28.)).h(r(1.)).my(r(4.)).bg(p.line));
            }
        }
        column
    }
}

/// The words of a server that does not work.
fn down_line(s: &CardStrings, server: &super::DownServer) -> String {
    match (&server.error, server.failed) {
        (_, false) => s.mcp_backoff.replace("{name}", &server.name),
        (Some(error), true) => s
            .mcp_failed
            .replace("{name}", &server.name)
            .replace("{error}", error),
        (None, true) => s.mcp_failed_bare.replace("{name}", &server.name),
    }
}

/// One cell of the rail, put in words.
struct Cell {
    icon: I,
    figure: String,
    color: Hsla,
    strong: bool,
    alert: bool,
    tip: String,
}

fn rail_cell(s: &CardStrings, p: &Palette, d: &Overview, item: RailItem) -> Cell {
    match item {
        RailItem::Changes => match d.changes_totals() {
            Some((added, removed, files)) if files > 0 => Cell {
                icon: I::FileText,
                figure: format!("+{added}"),
                color: p.green,
                strong: false,
                alert: false,
                tip: s
                    .tip_changes
                    .replace("{added}", &added.to_string())
                    .replace("{removed}", &removed.to_string())
                    .replace("{files}", &files.to_string()),
            },
            _ => Cell {
                icon: I::FileText,
                figure: "0".to_owned(),
                color: p.muted,
                strong: false,
                alert: false,
                tip: s.tip_changes_none.to_owned(),
            },
        },
        RailItem::Context => match &d.context {
            Some(SessionContext::Window(ctx)) => {
                let mut tip = s
                    .tip_context
                    .replace("{percent}", &ctx.percent().to_string())
                    .replace("{used}", &thousands(s, ctx.used))
                    .replace("{window}", &thousands(s, ctx.window));
                for share in &ctx.shares {
                    let index = CATEGORIES
                        .iter()
                        .position(|c| *c == share.category)
                        .unwrap_or_default();
                    tip.push_str(&format!("\n{} — {} %", s.categories[index], share.percent));
                }
                Cell {
                    icon: I::ChartPie,
                    figure: format!("{} %", ctx.percent()),
                    color: p.muted,
                    strong: false,
                    alert: false,
                    tip,
                }
            }
            Some(SessionContext::Tokens(n)) => Cell {
                icon: I::ChartPie,
                figure: if *n >= 1000 {
                    thousands(s, *n)
                } else {
                    n.to_string()
                },
                color: p.muted,
                strong: false,
                alert: false,
                tip: s
                    .context_tokens
                    .replace("{n}", &crate::i18n::group_digits(*n)),
            },
            None => Cell {
                icon: I::ChartPie,
                figure: "—".to_owned(),
                color: p.muted,
                strong: false,
                alert: false,
                tip: s.tip_context_none.to_owned(),
            },
        },
        RailItem::Outbox => {
            let (count, more) = d.outbox_count;
            let n = if more {
                format!("{count}+")
            } else {
                count.to_string()
            };
            Cell {
                icon: I::Inbox,
                figure: n.clone(),
                color: if count > 0 { p.amber } else { p.muted },
                strong: count > 0,
                alert: false,
                tip: if count == 0 && !more {
                    s.outbox_empty.to_owned()
                } else {
                    s.tip_outbox.replace("{n}", &n)
                },
            }
        }
        RailItem::Mcp => match d.mcp {
            Some((ok, total)) if ok < total => {
                let names: Vec<String> = d.down.iter().map(|server| down_line(s, server)).collect();
                Cell {
                    icon: I::Network,
                    figure: s.rail_down.replace("{n}", &(total - ok).to_string()),
                    color: p.red,
                    strong: true,
                    alert: true,
                    tip: s
                        .tip_mcp_down
                        .replace("{ok}", &ok.to_string())
                        .replace("{n}", &total.to_string())
                        .replace("{names}", &names.join("; ")),
                }
            }
            Some((_, total)) => Cell {
                icon: I::Network,
                figure: format!("{total}/{total}"),
                color: p.muted,
                strong: false,
                alert: false,
                tip: s.tip_mcp_ok.replace("{n}", &total.to_string()),
            },
            None => Cell {
                icon: I::Network,
                figure: "—".to_owned(),
                color: p.muted,
                strong: false,
                alert: false,
                tip: s.mcp.to_owned(),
            },
        },
        RailItem::Limits => {
            // The tightest current window, as the status bar's gauge.
            let tightest = d
                .limits
                .iter()
                .filter(|(_, percent, _, _)| percent.is_some())
                .max_by_key(|(_, percent, _, _)| percent.unwrap_or(0));
            match tightest {
                Some((name, Some(percent), left, warns)) => Cell {
                    icon: I::Hourglass,
                    figure: format!("{percent} %"),
                    color: if *warns { p.amber } else { p.muted },
                    strong: *warns,
                    alert: false,
                    tip: s
                        .tip_limits
                        .replace("{name}", name)
                        .replace("{percent}", &percent.to_string())
                        .replace("{left}", left),
                },
                _ => Cell {
                    icon: I::Hourglass,
                    figure: "—".to_owned(),
                    color: p.muted,
                    strong: false,
                    alert: false,
                    tip: s.tip_limits_none.to_owned(),
                },
            }
        }
    }
}
