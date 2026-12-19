//! Keep tab labels and shortcuts local to the owner window. The helper owns each live document.
use super::*;
use navak_ipc::{PreviewTabAction as Action, PreviewTabs, PreviewTabsRequest};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Tabs {
    state: Option<PreviewTabs>,
    labels: HashMap<u32, String>,
    parked: HashMap<u32, navigation::Navigation>,
    queued: Option<Action>,
    pending: Option<(RequestId, bool)>,
    unavailable: bool,
    needs_sync: bool,
    rejected: bool,
}

impl Tabs {
    pub(super) fn current(&self) -> Option<u32> {
        let tabs = self.state.as_ref()?;
        tabs.items.contains(&tabs.active).then_some(tabs.active)
    }
    pub(super) fn single(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.items.len() == 1)
    }

    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn busy(&self) -> bool {
        self.needs_sync
            || self.queued.is_some()
            || self.pending.is_some_and(|(_, interactive)| interactive)
    }

    pub(super) fn owns(&self, id: RequestId) -> bool {
        self.pending.is_some_and(|(request, _)| request == id)
    }

    pub(super) fn queue_read(&mut self) -> bool {
        if self.unavailable
            || (self.state.is_some() && !self.needs_sync)
            || self.queued.is_some()
            || self.waiting()
        {
            return false;
        }
        self.queued = Some(Action::Read);
        true
    }

    pub(super) fn next(&mut self, view_id: u64, counter: &mut u64) -> Option<PanelRequest> {
        let action = self.queued.take()?;
        *counter += 1;
        let request = RequestId(PREVIEW_REQUESTS + *counter);
        self.pending = Some((request, action != Action::Read));
        Some(PanelRequest {
            request,
            op: PanelOp::PreviewTabs(PreviewTabsRequest { view_id, action }),
        })
    }

    pub(super) fn remember(&mut self, address: Option<&str>) {
        if let (Some(state), Some(address)) = (&self.state, address) {
            // The tab shows just the resource name. Query parameters and fragments stay in the address bar.
            let path = address.split(['?', '#']).next().unwrap_or("/");
            let title = path
                .rsplit('/')
                .find(|part| !part.is_empty())
                .unwrap_or("/");
            self.labels.insert(state.active, title.to_owned());
        }
    }

    pub(super) fn answer(
        &mut self,
        reply: Result<PanelReply, ActionError>,
        nav: &mut navigation::Navigation,
    ) {
        let Some((_, interactive)) = self.pending.take() else {
            return;
        };
        match reply {
            Ok(PanelReply::PreviewTabs(state)) => {
                if let Some(old) = self.state.as_ref().map(|old| old.active)
                    && old != state.active
                {
                    let previous = std::mem::take(nav);
                    if state.items.contains(&old) {
                        self.parked.insert(old, previous);
                    }
                    *nav = self.parked.remove(&state.active).unwrap_or_default();
                    nav.reread();
                }
                self.rejected = state.rejected;
                self.needs_sync = false;
                self.parked.retain(|id, _| state.items.contains(id));
                self.labels.retain(|id, _| state.items.contains(id));
                self.state = Some(state);
            }
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::Unsupported,
                ..
            }) => {
                self.unavailable = true;
                self.needs_sync = false;
            }
            _ => {
                // The helper may have committed a command whose reply was lost.
                // Reconcile before letting an address or viewport action target the page.
                self.rejected = interactive || self.rejected;
                self.needs_sync |= interactive;
            }
        }
    }
}

impl Preview {
    pub(in crate::side_panel) fn tab_position(&self) -> (usize, usize) {
        self.embedded
            .active
            .as_ref()
            .and_then(|a| a.tabs.state.as_ref())
            .map_or((0, 0), |tabs| {
                let position = tabs.items.iter().position(|tab| *tab == tabs.active);
                (tabs.items.len(), position.map_or(0, |index| index + 1))
            })
    }

    fn tab_action(&mut self, id: u64, action: Action) -> Option<PanelRequest> {
        let active = self
            .embedded
            .active
            .as_mut()
            .filter(|a| a.id == id && a.exposure == Exposure::Clear)?;
        let tabs = &mut active.tabs;
        let state = tabs.state.as_ref()?;
        if tabs.busy() || active.action.is_some() || active.nav.busy() || active.applied.is_none() {
            return None;
        }
        let allowed = match action {
            Action::Read => false,
            Action::New => state.items.len() < navak_ipc::PREVIEW_MAX_TABS,
            Action::Select { tab } => state.active != tab && state.items.contains(&tab),
            Action::Close { tab } => state.active == tab && state.items.len() > 1,
        };
        if !allowed {
            return None;
        }
        active.picker.cancel();
        active.recording.cancel();
        tabs.remember(active.nav.address());
        tabs.queued = Some(action);
        tabs.rejected = false;
        active.update(&mut self.next)
    }
}

impl Active {
    fn tab_button(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        action: Action,
        view: &Entity<SidePanelView>,
        disabled: bool,
    ) -> AnyElement {
        let view = view.clone();
        let key = self.id;
        let mut context = gpui_kit::KeyContext::default();
        context.add("BrowserRuntimeControl");
        context.set("control", id);
        Button::new(id)
            .small()
            .ghost()
            .tab_stop(true)
            .icon(icon)
            .key_context(context)
            .tooltip(label)
            .accessibility_label(label)
            .disabled(disabled || self.tabs.busy() || self.nav.busy() || self.action.is_some())
            .on_click(move |_, window, cx| {
                view.update(cx, |panel, cx| {
                    window.focus(&panel.focus_handle, cx);
                    let request = panel.preview.tab_action(key, action);
                    panel.emit_all(request, cx);
                    cx.notify();
                })
            })
            .into_any_element()
    }

    pub(super) fn new_tab_button(
        &self,
        s: &PreviewStrings,
        view: &Entity<SidePanelView>,
    ) -> AnyElement {
        self.tab_button(
            "new-tab",
            IconName::Plus,
            s.new_tab,
            Action::New,
            view,
            self.tabs
                .state
                .as_ref()
                .is_some_and(|tabs| tabs.items.len() >= navak_ipc::PREVIEW_MAX_TABS),
        )
    }

    pub(super) fn tab_strip(
        &self,
        s: &'static PreviewStrings,
        t: &NavakTokens,
        view: &Entity<SidePanelView>,
    ) -> Option<AnyElement> {
        let state = self.tabs.state.as_ref()?;
        let mut strip = v_flex().w_full();
        if state.items.len() > 1 {
            let mut row = h_flex().w_full().gap(px_rems(2));
            for (index, tab) in state.items.iter().copied().enumerate() {
                let label = self.tabs.labels.get(&tab).map_or("/", String::as_str);
                let full = format!("{} {} · {}", s.tab, index + 1, label);
                let short = if state.items.len() > 3 || label == "/" {
                    (index + 1).to_string()
                } else {
                    let mut chars = label.chars();
                    let mut text: String = chars.by_ref().take(12).collect();
                    if chars.next().is_some() {
                        text.push('…');
                    }
                    text
                };
                let mut context = gpui_kit::KeyContext::default();
                context.add("BrowserRuntimeControl");
                context.set("control", format!("tab-{}", index + 1));
                let view = view.clone();
                let key = self.id;
                row = row.child(
                    Button::new(("preview-tab", tab as usize))
                        .small()
                        .ghost()
                        .min_w_0()
                        .tab_stop(true)
                        .key_context(context)
                        .label(short)
                        .accessibility_label(full.clone())
                        .tooltip(full)
                        .selected(tab == state.active)
                        .toggled(tab == state.active)
                        .disabled(self.tabs.busy() || self.nav.busy() || self.action.is_some())
                        .on_click(move |_, window, cx| {
                            view.update(cx, |panel, cx| {
                                window.focus(&panel.focus_handle, cx);
                                let request = panel.preview.tab_action(key, Action::Select { tab });
                                panel.emit_all(request, cx);
                                cx.notify();
                            })
                        }),
                );
            }
            strip = strip.child(
                row.child(self.new_tab_button(s, view))
                    .child(self.tab_button(
                        "close-tab",
                        IconName::Close,
                        s.close_tab,
                        Action::Close { tab: state.active },
                        view,
                        false,
                    )),
            );
        } else if !self.tabs.rejected {
            return None;
        }
        if self.tabs.rejected {
            strip = strip.child(
                div()
                    .id("browser-tab-error")
                    .role(Role::Status)
                    .text_role(t.font.body)
                    .text_color(t.text.secondary)
                    .child(s.tab_refused),
            );
        }
        Some(strip.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_tabs_refreshes_the_address_and_forgets_closed_labels() {
        let mut tabs = Tabs::default();
        let mut counter = 0;
        let reply = |active, items| {
            Ok(PanelReply::PreviewTabs(PreviewTabs {
                active,
                items,
                rejected: false,
            }))
        };
        let mut nav = navigation::Navigation::default();
        assert!(tabs.queue_read());
        tabs.next(7, &mut counter).unwrap();
        tabs.answer(reply(9, vec![9]), &mut nav);
        tabs.remember(Some("/docs/intro?token=fixture#intro"));
        assert_eq!(tabs.labels[&9], "intro");
        tabs.queued = Some(Action::New);
        tabs.next(7, &mut counter).unwrap();
        tabs.answer(Err(ActionError::Unknown), &mut nav);
        assert!(tabs.busy());
        assert!(tabs.queue_read());
        assert!(matches!(
            tabs.next(7, &mut counter).unwrap().op,
            PanelOp::PreviewTabs(PreviewTabsRequest {
                action: Action::Read,
                ..
            })
        ));
        tabs.answer(reply(10, vec![9, 10]), &mut nav);
        tabs.remember(Some("/details"));
        tabs.queued = Some(Action::Close { tab: 10 });
        tabs.next(7, &mut counter).unwrap();
        tabs.answer(reply(9, vec![9]), &mut nav);
        assert_eq!(tabs.labels.len(), 1);
        assert_eq!(tabs.labels[&9], "intro");
    }
}
