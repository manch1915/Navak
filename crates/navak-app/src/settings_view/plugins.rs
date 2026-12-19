//! Browse signed declarations and retain one checked snapshot until the selection expires.
use gpui_kit::component::{Icon, IconName, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div,
};
use navak_ipc::{PluginInfo, PluginRequest, PluginResult};
use navak_plugins::{Node, PanelTree};
use std::time::Duration;

use super::{
    SettingsView,
    section::{Section, SectionCx, row_button},
    strings::SettingsStrings,
};
use crate::{
    engine::{ActionError, Command, PanelOp, PanelReply, PanelRequest, RequestId},
    plugin_panel::PluginPanel,
    secrets::Redaction,
    ui::ButtonKind,
    window::MainWindow,
};

pub(crate) const REQUESTS: u64 =
    (super::devices::REQUESTS + crate::side_panel::cards::CARDS_REQUESTS) / 2;
pub(crate) fn owns(id: RequestId) -> bool {
    (REQUESTS..crate::palette_view::plugins::REQUESTS).contains(&id.0)
}

#[derive(Debug)]
pub(crate) struct Labels {
    title: &'static str,
    empty: &'static str,
    failed: &'static str,
    back: &'static str,
    next: &'static str,
    loading: &'static str,
}
pub(crate) const EN: Labels = Labels {
    title: "Extension panels",
    empty: "No panels available",
    failed: "Panel unavailable",
    back: "Back",
    next: "Next page",
    loading: "Loading…",
};
pub(crate) const RU: Labels = Labels {
    title: "Панели расширений",
    empty: "Нет доступных панелей",
    failed: "Панель недоступна",
    back: "Назад",
    next: "Следующая страница",
    loading: "Загрузка…",
};

#[derive(Clone, PartialEq, Eq)]
enum Choice {
    Plugin(String, String),
    Panel(String, String, String),
    Next(String),
    Back,
}

#[derive(Default)]
pub(crate) struct Page {
    visible: bool,
    session: Option<navak_core::model::SessionId>,
    sequence: u64,
    pending: Option<(RequestId, PluginRequest)>,
    cursors: Vec<String>,
    next: Option<String>,
    plugins: Vec<PluginInfo>,
    listed: bool,
    selected: Option<PluginInfo>,
    opened: Option<String>,
    candidate: Option<PanelTree>,
    cached: Option<Entity<PluginPanel>>,
    failed: bool,
}
impl EventEmitter<PanelRequest> for Page {}

pub(crate) fn eligible(p: &PluginInfo) -> bool {
    let supported = p.operations.iter().enumerate().all(|(i, right)| {
        matches!(
            right.as_str(),
            "storage" | "read-session" | "send-to-session" | "outbox-propose"
        ) && !p.operations[..i].contains(right)
    });
    p.trusted && p.installed && p.enabled && supported
}

pub(crate) fn reads_session(p: &PluginInfo) -> bool {
    p.operations.iter().any(|right| right == "read-session")
}

pub(crate) fn command_uses_session(p: &PluginInfo) -> bool {
    p.operations.iter().any(|right| {
        matches!(
            right.as_str(),
            "read-session" | "send-to-session" | "outbox-propose"
        )
    })
}

impl Page {
    pub(crate) fn follow_session(
        &mut self,
        session: Option<navak_core::model::SessionId>,
        cx: &mut Context<Self>,
    ) {
        if self.session != session {
            self.session = session;
            if self.selected.as_ref().is_some_and(reads_session) {
                self.invalidate(cx);
            }
        }
    }

    pub(crate) fn invalidate(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible;
        let sequence = self.sequence;
        *self = Self {
            visible,
            session: self.session.take(),
            sequence,
            ..Self::default()
        };
        cx.notify();
    }
    fn send(&mut self, op: PluginRequest, cx: &mut Context<Self>) {
        self.sequence += 1;
        let request = RequestId(REQUESTS + self.sequence);
        self.pending = Some((request, op.clone()));
        cx.emit(PanelRequest {
            request,
            op: PanelOp::Plugins(op),
        });
        cx.notify();
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.visible && self.pending.is_none() {
            self.send(
                PluginRequest::List {
                    after: self.cursors.last().cloned(),
                },
                cx,
            );
        }
    }
    fn choices(&self) -> Vec<Choice> {
        if self.opened.is_some() {
            return vec![Choice::Back];
        }
        if let Some(p) = &self.selected {
            return std::iter::once(Choice::Back)
                .chain(
                    p.panels
                        .iter()
                        .map(|(id, _)| Choice::Panel(p.id.clone(), p.review.clone(), id.clone())),
                )
                .collect();
        }
        let mut choices = Vec::new();
        if !self.cursors.is_empty() {
            choices.push(Choice::Back)
        }
        choices.extend(
            self.plugins
                .iter()
                .map(|p| Choice::Plugin(p.id.clone(), p.review.clone())),
        );
        choices.extend(self.next.clone().map(Choice::Next));
        choices
    }
    fn choose(&mut self, choice: &Choice, cx: &mut Context<Self>) {
        if !self.visible || !self.choices().contains(choice) {
            return;
        }
        self.pending = None;
        self.candidate = None;
        self.cached = None;
        self.failed = false;
        match choice {
            Choice::Plugin(id, review) => {
                self.selected = self
                    .plugins
                    .iter()
                    .find(|p| &p.id == id && &p.review == review)
                    .cloned();
                self.send(
                    PluginRequest::ListPanels {
                        id: id.clone(),
                        review: review.clone(),
                    },
                    cx,
                );
            }
            Choice::Panel(id, review, panel) => {
                self.opened = Some(panel.clone());
                let request = if self.selected.as_ref().is_some_and(reads_session) {
                    let Some(session) = self.session.clone() else {
                        self.denied(cx);
                        return;
                    };
                    PluginRequest::InSession {
                        id: id.clone(),
                        review: review.clone(),
                        session,
                        operation: navak_ipc::SessionPluginAction::Panel(panel.clone()),
                    }
                } else {
                    PluginRequest::RenderPanel {
                        id: id.clone(),
                        review: review.clone(),
                        panel: panel.clone(),
                    }
                };
                self.send(request, cx);
            }
            Choice::Next(after) => {
                self.listed = false;
                self.cursors.push(after.clone());
                self.next = None;
                self.plugins.clear();
                self.refresh(cx)
            }
            Choice::Back => {
                if self.opened.take().is_none() && self.selected.take().is_none() {
                    self.listed = false;
                    self.cursors.pop();
                    self.next = None;
                    self.plugins.clear();
                }
                self.refresh(cx);
            }
        }
        cx.notify();
    }
    fn denied(&mut self, cx: &mut Context<Self>) {
        self.invalidate(cx);
        self.failed = true;
    }
    pub(crate) fn answer(
        &mut self,
        id: RequestId,
        result: Result<PanelReply, ActionError>,
        lang: navak_redact::Lang,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible
            || self
                .pending
                .as_ref()
                .is_none_or(|(pending, _)| *pending != id)
        {
            return;
        }
        let Some((_, request)) = self.pending.take() else {
            return;
        };
        let Ok(PanelReply::Plugins(reply)) = result else {
            self.denied(cx);
            return;
        };
        match (request, *reply) {
            (
                PluginRequest::List { .. },
                PluginResult::Page {
                    plugins,
                    next_after,
                },
            ) => {
                self.listed = true;
                self.plugins = plugins.into_iter().filter(eligible).collect();
                self.next = next_after;
                if self.selected.as_ref().is_some_and(|selected| {
                    !self
                        .plugins
                        .iter()
                        .any(|p| p.id == selected.id && p.review == selected.review)
                }) {
                    self.denied(cx);
                    return;
                }
                if let Some(tree) = self.candidate.take() {
                    self.cached = PluginPanel::installed(tree, lang, window, cx).ok();
                    if self.cached.is_none() {
                        self.denied(cx);
                        return;
                    }
                }
                self.failed = false;
            }
            (PluginRequest::ListPanels { id, review }, PluginResult::Package { plugin })
                if eligible(&plugin) && plugin.id == id && plugin.review == review =>
            {
                self.selected = Some(plugin);
            }
            (
                PluginRequest::RenderPanel { .. }
                | PluginRequest::InSession {
                    operation: navak_ipc::SessionPluginAction::Panel(_),
                    ..
                },
                PluginResult::Panel { panel },
            ) => {
                let Some(tree) = serde_json::from_value::<PanelTree>(panel)
                    .ok()
                    .filter(displayable)
                else {
                    self.denied(cx);
                    return;
                };
                self.candidate = Some(tree);
                self.refresh(cx);
            }
            _ => {
                self.denied(cx);
                return;
            }
        }
        cx.notify();
    }
}

// Installed hosts expose render only. A control needs a signed action contract
// before it can be presented as interactive.
fn displayable(tree: &PanelTree) -> bool {
    if tree.validate(&navak_plugins::PanelLimits::PANEL).is_err() {
        return false;
    }
    let mut nodes = vec![&tree.root];
    while let Some(node) = nodes.pop() {
        match node {
            Node::Button { .. } | Node::Field(_) => return false,
            Node::List { children } | Node::Row { children } => nodes.extend(children),
            _ => {}
        }
    }
    true
}

pub(crate) fn attach(cx: &mut Context<MainWindow>) -> (Entity<Page>, Subscription) {
    let page = cx.new(|_| Page::default());
    let sub = cx.subscribe(&page, |this, page, request: &PanelRequest, cx| {
        if !this.send_command(Command::Panel(request.clone())) {
            let id = request.request;
            cx.defer(move |cx| {
                page.update(cx, |page, cx| {
                    if page.pending.as_ref().is_some_and(|(r, _)| *r == id) {
                        page.denied(cx)
                    }
                })
            });
        }
    });
    (page, sub)
}

pub(super) struct Installed {
    page: Entity<Page>,
    rendered: Vec<Choice>,
    watch: Option<Subscription>,
    poll: Option<Task<()>>,
}
impl Installed {
    pub(super) fn new(page: Entity<Page>) -> Self {
        Self {
            page,
            rendered: Vec::new(),
            watch: None,
            poll: None,
        }
    }
}

impl Section for Installed {
    fn id(&self) -> &'static str {
        "plugins"
    }
    fn title(&self, s: &SettingsStrings) -> &'static str {
        s.plugins.title
    }
    fn icon(&self) -> Icon {
        Icon::new(gpui_kit::assets::IconName::LayoutDashboard)
    }
    fn options(&self, cx: &App) -> usize {
        self.page.read(cx).choices().len()
    }
    fn activate(&mut self, i: usize, _: &mut Window, cx: &mut Context<SettingsView>) {
        if let Some(choice) = self.rendered.get(i) {
            self.page.update(cx, |page, cx| page.choose(choice, cx));
        }
    }
    fn shown(&mut self, _: &mut Window, cx: &mut Context<SettingsView>) {
        self.watch = Some(cx.observe(&self.page, |_, _, cx| cx.notify()));
        self.page.update(cx, |p, cx| {
            p.invalidate(cx);
            p.visible = true;
            p.refresh(cx)
        });
        let page = self.page.downgrade();
        self.poll = Some(cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if page.update(cx, |p, cx| p.refresh(cx)).is_err() {
                    break;
                }
            }
        }));
    }
    fn hidden(&mut self, _: &mut Window, cx: &mut Context<SettingsView>) {
        self.poll = None;
        self.watch = None;
        self.rendered.clear();
        self.page.update(cx, |p, cx| {
            p.visible = false;
            p.invalidate(cx)
        });
    }
    fn escape(&mut self, cx: &mut Context<SettingsView>) -> Option<usize> {
        self.page.update(cx, |p, cx| {
            p.choices().contains(&Choice::Back).then(|| {
                p.choose(&Choice::Back, cx);
                0
            })
        })
    }
    fn render(
        &mut self,
        scx: &SectionCx,
        _: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let page = self.page.read(cx);
        let words = &scx.strings.settings.plugins;
        let masker = Redaction::installed_masker(cx, scx.strings.secrets.lang);
        self.rendered = page.choices();
        let choices = &self.rendered;
        let mut body = v_flex();
        for (index, choice) in choices.iter().enumerate() {
            let label = match choice {
                Choice::Back => words.back,
                Choice::Next(_) => words.next,
                Choice::Plugin(id, _) => page
                    .plugins
                    .iter()
                    .find(|p| p.id == *id)
                    .map(|p| p.name.as_str())
                    .unwrap_or(""),
                Choice::Panel(_, _, id) => page
                    .selected
                    .iter()
                    .flat_map(|p| &p.panels)
                    .find(|(key, _)| key == id)
                    .map(|(_, title)| title.as_str())
                    .unwrap_or(""),
            };
            let label = masker.mask_owned(label.to_owned());
            let displayed = choice.clone();
            let target = self.page.clone();
            let button = match choice {
                Choice::Back | Choice::Next(_) => {
                    let icon = if matches!(choice, Choice::Back) {
                        IconName::ChevronLeft
                    } else {
                        IconName::ChevronRight
                    };
                    crate::ui::icon_button(scx.tokens, icon, false)
                        .id(("installed-panel", index))
                        .cursor_pointer()
                        .when(scx.focused(index), |b| {
                            b.border_2().border_color(scx.tokens.border.focus)
                        })
                }
                _ => row_button(
                    scx.tokens,
                    ("installed-panel", index),
                    ButtonKind::Secondary,
                    label.clone(),
                    scx.focused(index),
                ),
            };
            body = body.child(
                button
                    .role(gpui_kit::Role::Button)
                    .aria_label(label)
                    .on_click(cx.listener(move |settings, _, window, cx| {
                        if target.read(cx).choices().get(index) == Some(&displayed) {
                            settings.activate_option(index, window, cx);
                        }
                    })),
            );
        }
        if let Some(panel) = &page.cached {
            body = body.child(panel.clone());
        } else {
            let message = if page.failed {
                Some(words.failed)
            } else if !page.listed
                || page.opened.is_some()
                || matches!(&page.pending, Some((_, PluginRequest::ListPanels { .. })))
            {
                Some(words.loading)
            } else if choices.iter().all(|choice| matches!(choice, Choice::Back)) {
                Some(words.empty)
            } else {
                None
            };
            body = body.children(
                message.map(|text| div().text_color(scx.tokens.text.primary).child(text)),
            );
        }
        body.into_any_element()
    }
}

#[cfg(test)]
mod tests;
