//! Window-side presentation of one host-supplied declarative snapshot.

use crate::secrets::{Masker, Redaction};
use gpui_kit::{Focusable as _, TestSupportExt as _};
use navak_redact::Lang;
use std::collections::BTreeMap;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window,
    div,
};

use crate::panel_frame as frame;
use crate::theme::{ActiveTokens as _, NavakTokens, px_rems};
use navak_plugins::{Node, PanelError, PanelLimits, PanelTree};

/// A user gesture for the host that supplied this snapshot.
#[derive(Clone, PartialEq, Eq)]
pub struct PanelAction {
    /// Declared button action.
    pub action: String,
    /// Opaque value from the button.
    pub payload: String,
    /// Current field values, keyed by the checked field identifiers.
    pub fields: BTreeMap<String, String>,
}

/// Retains the immutable tree and editable fields across frames.
pub struct PluginPanel {
    source: Node,
    shown: Node,
    fields: BTreeMap<String, Field>,
    scope: Scope,
    lang: Lang,
    masker: Masker,
}

struct Field {
    input: Entity<InputState>,
    // The editor is empty when its previous value had to be withheld.
    withheld: bool,
}

#[derive(Clone, Copy)]
enum Scope {
    Panel,
    Installed,
    Card,
}

impl Scope {
    fn limits(self) -> PanelLimits {
        match self {
            Self::Panel | Self::Installed => PanelLimits::PANEL,
            Self::Card => PanelLimits::TOOL_CARD,
        }
    }

    fn masker(self, cx: &App, lang: Lang) -> Masker {
        match self {
            Self::Installed => Redaction::installed_masker(cx, lang),
            Self::Panel => Redaction::masker(cx, lang),
            Self::Card => Redaction::feed_masker(cx, lang),
        }
    }
}

impl EventEmitter<PanelAction> for PluginPanel {}

impl PluginPanel {
    /// Builds a panel for the artifact view after checking the received snapshot.
    ///
    /// # Errors
    /// Returns the contract error if the tree exceeds the panel limits.
    pub fn new_panel(
        tree: PanelTree,
        lang: Lang,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, PanelError> {
        Self::build(tree, Scope::Panel, lang, window, cx)
    }

    pub(crate) fn installed(
        tree: PanelTree,
        lang: Lang,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, PanelError> {
        Self::build(tree, Scope::Installed, lang, window, cx)
    }

    pub(crate) fn new_card(
        tree: PanelTree,
        lang: Lang,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, PanelError> {
        Self::build(tree, Scope::Card, lang, window, cx)
    }

    fn build(
        tree: PanelTree,
        scope: Scope,
        lang: Lang,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, PanelError> {
        tree.validate(&scope.limits())?;
        Ok(cx.new(|cx| {
            let mut panel = Self {
                source: tree.root,
                shown: Node::Divider,
                fields: BTreeMap::new(),
                scope,
                lang,
                masker: scope.masker(cx, lang),
            };
            panel.prepare(window, cx);
            cx.observe_global_in::<Redaction>(window, |panel, window, cx| {
                panel.follow_masks(window, cx);
            })
            .detach();
            panel
        }))
    }

    fn follow_masks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.scope.masker(cx, self.lang);
        if current != self.masker {
            self.masker = current;
            self.prepare(window, cx);
            cx.notify();
        }
    }

    // Recompute outside the scroll path. New input states discard undo history that
    // may contain a newly identified secret, while carrying over safe edits.
    fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = self.source.clone();
        let mut nodes = vec![&mut self.shown];
        while let Some(node) = nodes.pop() {
            match node {
                Node::List { children } | Node::Row { children } => nodes.extend(children),
                Node::Text { text } | Node::Heading { text } => {
                    *text = self.masker.mask_owned(std::mem::take(text))
                }
                Node::Button {
                    label,
                    action,
                    payload,
                } => {
                    *label = self
                        .masker
                        .mask_owned(control_name(label, action).to_owned());
                    if self.masker.mask(action).is_some() || self.masker.mask(payload).is_some() {
                        action.clear();
                        payload.clear();
                    }
                }
                Node::Field(f) => {
                    f.label = self
                        .masker
                        .mask_owned(control_name(&f.label, &f.id).to_owned());
                    let old = self.fields.get(&f.id);
                    let focused = old.is_some_and(|field| {
                        field.input.read(cx).focus_handle(cx).is_focused(window)
                    });
                    let previous = old.map_or_else(
                        || std::mem::take(&mut f.value),
                        |field| field.input.read(cx).value().to_string(),
                    );
                    let hidden = self.masker.mask(&previous);
                    let withheld = hidden.is_some()
                        || (previous.is_empty() && old.is_some_and(|field| field.withheld));
                    let hint = hidden.as_ref().map_or_else(
                        || {
                            self.masker
                                .mask_owned(f.placeholder.take().unwrap_or_default())
                        },
                        |m| m.text.clone(),
                    );
                    let initial = if hidden.is_some() {
                        String::new()
                    } else {
                        previous
                    };
                    f.value.clear();
                    f.placeholder = None;
                    let scope = self.scope;
                    let lang = self.lang;
                    let input = cx.new(|cx| {
                        InputState::new(window, cx)
                            .default_value(initial)
                            .placeholder(hint)
                            .validate(move |text, cx| {
                                text.len() <= scope.limits().max_string_bytes
                                    && scope.masker(cx, lang).mask(text).is_none()
                            })
                    });
                    if focused {
                        window.focus(&input.read(cx).focus_handle(cx), cx);
                    }
                    self.fields.insert(f.id.clone(), Field { input, withheld });
                }
                Node::Divider => {}
            }
        }
    }

    fn action(&self, action: &str, payload: &str, cx: &App) -> Option<PanelAction> {
        // A global change can arrive between the last frame and activation.
        let masker = self.scope.masker(cx, self.lang);
        if action.is_empty() || masker.mask(action).is_some() || masker.mask(payload).is_some() {
            return None;
        }
        let fields = self
            .fields
            .iter()
            .filter_map(|(id, field)| {
                let value = field.input.read(cx).value().to_string();
                if (field.withheld && value.is_empty())
                    || masker.mask(id).is_some()
                    || masker.mask(&value).is_some()
                {
                    None
                } else {
                    Some((id.clone(), value))
                }
            })
            .collect();
        Some(PanelAction {
            action: action.into(),
            payload: payload.into(),
            fields,
        })
    }
    fn element(
        &self,
        node: &Node,
        ordinal: &mut usize,
        t: &NavakTokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        let index = *ordinal;
        *ordinal += 1;
        match node {
            Node::Text { text } => frame::body(t, text.clone())
                .id(("plugin-text", index))
                .role(gpui_kit::Role::Label)
                .aria_label(text.clone())
                .aria_value(text.clone())
                .test_support()
                .into_any_element(),
            Node::Heading { text } => frame::title(t, text.clone()).into_any_element(),
            Node::Divider => div()
                .h(px_rems(1))
                .w_full()
                .bg(t.border.hairline)
                .into_any_element(),
            Node::Row { children } | Node::List { children } => {
                let group = if matches!(node, Node::Row { .. }) {
                    h_flex().flex_wrap()
                } else {
                    v_flex()
                };
                group
                    .min_w_0()
                    .gap(px_rems(6))
                    .children(
                        children
                            .iter()
                            .map(|child| self.element(child, ordinal, t, cx)),
                    )
                    .into_any_element()
            }
            Node::Field(f) => {
                let label = f.label.as_str();
                v_flex()
                    .min_w_0()
                    .gap(px_rems(2))
                    .child(frame::body(t, label.to_owned()))
                    .child(
                        Input::new(&self.fields[&f.id].input)
                            .id(("plugin-field", index))
                            .aria_label(label.to_owned()),
                    )
                    .into_any_element()
            }
            Node::Button {
                action,
                label,
                payload,
            } => {
                let view = cx.entity();
                let name = label.clone();
                let action = action.clone();
                let payload = payload.clone();
                frame::styled_button(
                    t,
                    cx,
                    Button::new(("plugin-action", index)),
                    name,
                    None,
                    frame::ActionKind::Quiet,
                    frame::Stance::enabled(!action.is_empty()),
                )
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    view.update(cx, |this, cx| {
                        if let Some(event) = this.action(&action, &payload, cx) {
                            cx.emit(event);
                        }
                    });
                })
                .into_any_element()
            }
        }
    }
}

fn control_name<'a>(label: &'a str, id: &'a str) -> &'a str {
    if label.trim().is_empty() { id } else { label }
}

impl Render for PluginPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_masks(window, cx);
        div()
            .min_w_0()
            .capture_key_down(|event, window, cx| {
                let mods = event.keystroke.modifiers;
                if event.keystroke.key == "tab" {
                    if mods == gpui_kit::Modifiers::shift() {
                        window.focus_prev(cx);
                    } else if !mods.modified() {
                        window.focus_next(cx);
                    } else {
                        return;
                    }
                    cx.stop_propagation();
                }
            })
            .child(self.element(&self.shown, &mut 0, cx.tokens(), cx))
    }
}

#[cfg(test)]
mod tests;
