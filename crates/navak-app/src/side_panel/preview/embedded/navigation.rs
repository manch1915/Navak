//! Manual navigation stays with the individual page, including its address draft.
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{AppContext as _, Context, Focusable as _, Subscription};
use navak_ipc::{PreviewNavigateAction as Action, PreviewNavigateRequest, PreviewNavigation};

use super::*;

#[derive(Default)]
pub(super) struct Navigation {
    state: Option<PreviewNavigation>,
    queued: Option<Action>,
    pending: Option<(RequestId, bool)>,
    unsupported: bool,
    rejected: bool,
    editor: Option<Editor>,
}

struct Editor {
    input: Entity<InputState>,
    _events: Subscription,
}

impl Navigation {
    pub(super) fn editing(&self) -> bool {
        self.editor.is_some()
    }
    pub(super) fn reread(&mut self) {
        self.state = None;
        self.queued = Some(Action::Read);
    }

    pub(super) fn address(&self) -> Option<&str> {
        self.state.as_ref()?.address.as_deref()
    }
    pub(super) fn owns(&self, request: RequestId) -> bool {
        self.pending.is_some_and(|(id, _)| id == request)
    }

    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn busy(&self) -> bool {
        self.queued.is_some() || self.pending.is_some_and(|(_, interactive)| interactive)
    }

    pub(super) fn next(&mut self, view_id: u64, next: &mut u64) -> Option<PanelRequest> {
        let action = self.queued.take()?;
        let interactive = action != Action::Read;
        *next += 1;
        let request = RequestId(PREVIEW_REQUESTS + *next);
        self.pending = Some((request, interactive));
        Some(PanelRequest {
            request,
            op: PanelOp::PreviewNavigate(PreviewNavigateRequest { view_id, action }),
        })
    }

    /// A failed location read doubles as the visible page's heartbeat.
    pub(super) fn answer(&mut self, result: Result<PanelReply, ActionError>) -> bool {
        let Some((_, interactive)) = self.pending.take() else {
            return false;
        };
        match result {
            Ok(PanelReply::PreviewNavigation(state)) => {
                if interactive {
                    self.rejected = state.rejected;
                    if !state.rejected {
                        self.editor = None;
                    }
                }
                self.state = Some(state);
            }
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::Unsupported,
                ..
            }) => {
                self.unsupported = true;
                self.queued = None;
                self.editor = None;
                self.state = None;
            }
            _ if interactive => self.rejected = true,
            _ => return false,
        }
        true
    }
}

impl Preview {
    pub(in crate::side_panel) fn navigation_status(&self) -> (bool, bool, bool, bool, bool) {
        let Some(nav) = self.embedded.active.as_ref().map(|active| &active.nav) else {
            return (false, false, false, false, false);
        };
        let state = nav.state.as_ref();
        (
            state.is_some(),
            state.is_some_and(|s| s.can_back),
            state.is_some_and(|s| s.can_forward),
            nav.editor.is_some(),
            nav.rejected,
        )
    }

    pub(in crate::side_panel) fn poll_location(&mut self) -> Option<PanelRequest> {
        let active = self.embedded.active.as_mut()?;
        if active.exposure != Exposure::Clear
            || !active.ready
            || active.applied.is_none()
            || active.layout.is_some()
            || active.action.is_some()
            || active.nav.waiting()
            || active.nav.busy()
            || active.nav.unsupported
            || active.tabs.waiting()
        {
            return None;
        }
        if active.nav.state.is_none() || !active.tabs.queue_read() {
            active.nav.queued = Some(Action::Read);
        }
        active.update(&mut self.next)
    }

    pub(super) fn navigate(&mut self, id: u64, action: Action) -> Option<PanelRequest> {
        let active = self
            .embedded
            .active
            .as_mut()
            .filter(|a| a.id == id && a.exposure == Exposure::Clear)?;
        let nav = &mut active.nav;
        let state = nav.state.as_ref()?;
        if active.applied.is_none() || nav.busy() || active.action.is_some() || active.tabs.busy() {
            return None;
        }
        match &action {
            Action::Back if !state.can_back => return None,
            Action::Forward if !state.can_forward => return None,
            Action::Visit { address }
                if address.is_empty() || address.len() > navak_ipc::PREVIEW_ADDRESS_BYTES =>
            {
                nav.rejected = true;
                return None;
            }
            _ => {}
        }
        nav.rejected = false;
        active.picker.cancel();
        if action != Action::Read {
            active.recording.cancel();
        }
        nav.queued = Some(action);
        active.update(&mut self.next)
    }

    pub(in crate::side_panel) fn cancel_address(&mut self) -> bool {
        self.embedded.active.as_mut().is_some_and(|a| {
            a.nav.rejected = false;
            a.nav.editor.take().is_some()
        })
    }
}

impl SidePanelView {
    /// Anchor keyboard navigation to the panel only when an answer removes the
    /// focused address editor. A rejection keeps the editor available for correction.
    pub(crate) fn on_panel_answer_in_window(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self
            .preview
            .embedded
            .active
            .as_ref()
            .filter(|page| page.nav.owns(request))
            .and_then(|page| page.nav.editor.as_ref())
            .is_some_and(|editor| editor.input.read(cx).focus_handle(cx).is_focused(window));
        self.on_answer(request, outcome, cx);
        if focused
            && self
                .preview
                .embedded
                .active
                .as_ref()
                .is_none_or(|page| !page.nav.editing())
        {
            window.focus(&self.focus_handle, cx);
        }
    }

    pub(crate) fn set_project_address_for_check(
        &mut self,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = self
            .preview
            .embedded
            .active
            .as_ref()
            .and_then(|a| a.nav.editor.as_ref())
        else {
            return false;
        };
        if !editor.input.read(cx).focus_handle(cx).is_focused(window) {
            return false;
        }
        editor.input.update(cx, |field, cx| {
            field.set_value(value.to_owned(), window, cx)
        });
        true
    }
    fn edit_address(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self
            .preview
            .embedded
            .active
            .as_mut()
            .filter(|a| a.id == id && a.exposure == Exposure::Clear)
        else {
            return;
        };
        let Some(state) = active.nav.state.as_ref() else {
            return;
        };
        if active.nav.busy() || active.tabs.busy() {
            return;
        }
        let value = state.address.clone().unwrap_or_default();
        active.picker.cancel();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("/"));
        input.update(cx, |field, cx| {
            field.set_value(value, window, cx);
            field.focus(window, cx);
        });
        let events = cx.subscribe_in(
            &input,
            window,
            move |panel, field, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    panel.submit_address(id, field, window, cx);
                }
            },
        );
        active.nav.editor = Some(Editor {
            input,
            _events: events,
        });
        active.nav.rejected = false;
        cx.notify();
    }

    fn submit_address(
        &mut self,
        id: u64,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .preview
            .embedded
            .active
            .as_ref()
            .filter(|a| a.id == id && a.exposure == Exposure::Clear)
            .and_then(|a| a.nav.editor.as_ref());
        if !current.is_some_and(|editor| &editor.input == input) {
            return;
        }
        let address = input.read(cx).value().to_string();
        // Enter and the Go button both leave a rejected draft ready for typing.
        input.update(cx, |field, cx| field.focus(window, cx));
        let request = self.preview.navigate(id, Action::Visit { address });
        self.emit_all(request, cx);
        cx.notify();
    }
}

impl Active {
    pub(super) fn navigation_row(
        &self,
        s: &'static PreviewStrings,
        t: &NavakTokens,
        view: &Entity<SidePanelView>,
    ) -> Option<AnyElement> {
        let state = self.nav.state.as_ref()?;
        let id = self.id;
        let disabled = self.nav.busy() || self.action.is_some() || self.tabs.busy();
        let arrow = |forward: bool,
                     icon: IconName,
                     key: &'static str,
                     label: &'static str,
                     available: bool| {
            let view = view.clone();
            Button::new(key)
                .small()
                .ghost()
                .icon(icon)
                .tab_stop(true)
                .accessibility_label(label)
                .tooltip(label)
                .key_context(if forward {
                    "BrowserRuntimeControl control=forward"
                } else {
                    "BrowserRuntimeControl control=back"
                })
                .disabled(disabled || !available)
                .on_click(move |_, _, cx| {
                    view.update(cx, |panel, cx| {
                        let action = if forward {
                            Action::Forward
                        } else {
                            Action::Back
                        };
                        let request = panel.preview.navigate(id, action);
                        panel.emit_all(request, cx);
                        cx.notify();
                    })
                })
        };
        let mut row = h_flex()
            .w_full()
            .gap(px_rems(2))
            .child(arrow(
                false,
                IconName::ArrowLeft,
                "preview-back",
                s.back,
                state.can_back,
            ))
            .child(arrow(
                true,
                IconName::ArrowRight,
                "preview-forward",
                s.forward,
                state.can_forward,
            ));
        let field = div().min_w_0().flex_1().overflow_hidden();
        if let Some(editor) = &self.nav.editor {
            let view = view.clone();
            let input = editor.input.clone();
            row = row
                .child(
                    field.child(
                        Input::new(&input)
                            .small()
                            .aria_label(s.address)
                            .readonly(self.nav.busy())
                            .disabled(self.action.is_some() || self.tabs.busy()),
                    ),
                )
                .child(
                    Button::new("preview-go")
                        .small()
                        .ghost()
                        .icon(IconName::ArrowRight)
                        .tab_stop(true)
                        .key_context("BrowserRuntimeControl control=go")
                        .accessibility_label(s.visit)
                        .tooltip(s.visit)
                        .disabled(disabled)
                        .on_click(move |_, window, cx| {
                            view.update(cx, |panel, cx| {
                                panel.submit_address(id, &input, window, cx);
                            })
                        }),
                );
        } else {
            let view = view.clone();
            row = row.child(
                field.child(
                    address_button(s.address, state.address.as_deref(), t.border.focus)
                        .disabled(disabled)
                        .on_click(move |_, window, cx| {
                            view.update(cx, |panel, cx| panel.edit_address(id, window, cx))
                        }),
                ),
            );
        }
        if self.tabs.single() {
            row = row.child(self.new_tab_button(s, view));
        }
        let mut bar = v_flex().w_full().child(row);
        if self.nav.rejected {
            bar = bar.child(
                div()
                    .id("preview-address-error")
                    .role(Role::Status)
                    .text_role(t.font.body)
                    .text_color(t.text.secondary)
                    .child(s.address_refused),
            );
        }
        Some(bar.into_any_element())
    }
}

fn address_button(action: &'static str, address: Option<&str>, focus: gpui_kit::Hsla) -> Button {
    Button::new("preview-address")
        .small()
        .ghost()
        // The address clips its children. Paint keyboard focus inside its bounds,
        // where both the clip and the ghost button's hover border leave it visible.
        .focus(|style| {
            style.shadow(vec![
                gpui_kit::BoxShadow::new(px(0.), px(0.), focus)
                    .spread_radius(px(2.))
                    .inset(),
            ])
        })
        .w_full()
        .justify_start()
        .tab_stop(true)
        .key_context("BrowserRuntimeControl control=address")
        .label(address.unwrap_or(action).to_owned())
        .accessibility_label(address_name(action, address))
        .tooltip(action)
}

fn address_name(action: &str, address: Option<&str>) -> String {
    match address {
        Some(path) => format!("{action}, {path}"),
        None => action.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn clipped_address_button_has_an_inside_edge_for_keyboard_focus(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let cx = cx.add_empty_window();
        cx.draw(
            gpui_kit::Point::default(),
            gpui_kit::size(px(240.), px(24.)),
            |window, cx| {
                let focus = gpui_kit::component::Theme::global(cx).ring;
                let handle = cx.focus_handle();
                let button = address_button("Edit project address", Some("/"), focus);
                let mut button = gpui_kit::InteractiveElement::track_focus(button, &handle);
                let before = button.interactivity().compute_style(None, None, window, cx);
                assert!(before.box_shadow.is_empty());

                window.focus(&handle, cx);
                let focused = button.interactivity().compute_style(None, None, window, cx);
                assert!(focused.box_shadow.iter().any(|edge| {
                    edge.inset
                        && edge.color == focus
                        && edge.spread_radius >= px(1.)
                        && edge.blur_radius == px(0.)
                }));
                gpui_kit::div()
            },
        );
    }

    #[test]
    fn address_button_announces_its_visible_value_and_action() {
        let hint = "Изменить адрес страницы проекта";
        assert_eq!(address_name(hint, None), hint);
        assert_eq!(
            address_name(hint, Some("/")),
            "Изменить адрес страницы проекта, /"
        );
        assert_eq!(
            address_name("Edit project address", Some("/details?day=monday")),
            "Edit project address, /details?day=monday"
        );
    }
}
