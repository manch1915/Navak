//! The parts of the field's card besides the text: the buttons of its
//! bottom row, the line under it, and the branch that line names.

use std::path::PathBuf;

use gpui_kit::assets::IconName as I;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};

use super::look::{self, FieldLook, r, size};
use super::{ComposerView, FieldButton, Press, place};
use crate::theme::ui_font;

/// The branch the line under the field names, read for one folder.
#[derive(Default)]
pub(super) struct Branch {
    /// The folder the branch was read (or is being read) for.
    read_for: Option<PathBuf>,
    /// What was read.
    name: Option<String>,
    /// The read on its way; dropped with a newer one.
    task: Option<gpui_kit::Task<()>>,
}

impl Branch {
    /// Forgets what was read: the next frame reads again (after a turn the
    /// agent may have switched branches).
    pub(super) fn stale(&mut self) {
        self.read_for = None;
    }
}

/// A quiet square button holding one icon.
fn icon_button(
    id: &'static str,
    icon: I,
    tooltip: &'static str,
    look: &FieldLook,
    cx: &mut Context<ComposerView>,
) -> Button {
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(look.muted)
                .hover(look.raised)
                .active(look.raised),
        )
        .w(r(look::ICON_BUTTON))
        .h(r(look::ICON_BUTTON))
        .rounded(px(7.))
        .icon(Icon::new(icon).size(r(16.)))
        .accessibility_label(tooltip)
        .tooltip(tooltip)
}

impl ComposerView {
    /// The paperclip at the bottom row's start: picks files to attach.
    pub(super) fn attach_button(&self, look: &FieldLook, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.strings.composer;
        let view = cx.entity();
        let prompt = s.attach_pick_prompt;
        icon_button("composer-attach", I::Paperclip, s.attach_pick, look, cx)
            .disabled(self.desk.current().is_none())
            .on_click(move |_, _, cx| {
                let picked = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: true,
                    prompt: Some(prompt.into()),
                });
                view.update(cx, |_, cx| {
                    cx.spawn(async move |this, cx| {
                        let Ok(Ok(Some(paths))) = picked.await else {
                            return;
                        };
                        let _ = this.update(cx, |this, cx| this.drop_paths(&paths, cx));
                    })
                    .detach();
                });
            })
            .into_any_element()
    }

    /// Starts a local take and returns focus to the editor for voice typing.
    pub(super) fn dictation_button(&self, look: &FieldLook, cx: &mut Context<Self>) -> AnyElement {
        use super::dictation::State;
        let s = &self.strings.composer.dictation;
        let view = cx.entity();
        let (icon, tip, finishing) = match self.voice {
            State::Starting(_) | State::Recording(_) => (I::Square, s.finish, false),
            State::Finishing(_) => (I::Square, s.transcribing, true),
            _ => (I::Mic, s.start, false),
        };
        let disabled = finishing || (self.voice.take().is_none() && !self.editable(cx));
        icon_button("composer-dictation", icon, tip, look, cx)
            .when(matches!(self.voice, State::Recording(_)), |button| {
                button
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .foreground(look.red)
                            .hover(look.red.opacity(0.2))
                            .active(look.red.opacity(0.25)),
                    )
                    .bg(look.red.opacity(0.12))
            })
            .disabled(disabled)
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.toggle_dictation(window, cx));
            })
            .into_any_element()
    }

    /// The round button at the row's end: send, or stop a running turn.
    pub(super) fn send_button(
        &self,
        kind: FieldButton,
        tooltip: SharedString,
        look: &FieldLook,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.strings.composer;
        let view = cx.entity();
        let round = |button: Button, fill, ink, hover, cx: &mut Context<Self>| {
            button
                .custom(
                    ButtonCustomVariant::new(cx)
                        .foreground(ink)
                        .hover(hover)
                        .active(hover),
                )
                .bg(fill)
                .w(r(look::SEND))
                .h(r(look::SEND))
                .rounded(px(look::SEND / 2.))
        };
        match kind {
            FieldButton::Stop => round(
                Button::new("composer-stop"),
                look.raised,
                look.text,
                look.line_strong,
                cx,
            )
            .icon(Icon::new(I::Square).size(r(13.)))
            .accessibility_label(s.stop)
            .tooltip(format!("{} \u{b7} Esc", s.stop))
            .on_click(move |_, _, cx| {
                view.update(cx, |_, cx| cx.emit(crate::queue_view::ComposerStop));
            })
            .into_any_element(),
            FieldButton::Send { enabled } => {
                // The accent marks an action that is there to take; a send
                // with nothing to send stays on the quiet plate.
                let (fill, ink, hover) = if enabled {
                    (look.accent, look.on_accent, look.accent.opacity(0.85))
                } else {
                    (look.raised, look.muted, look.raised)
                };
                round(Button::new("composer-send"), fill, ink, hover, cx)
                    .icon(Icon::new(I::ArrowUp).size(r(16.)))
                    .accessibility_label(tooltip.clone())
                    .tooltip(tooltip)
                    .disabled(!enabled)
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.submit(Press::Enter, window, cx));
                    })
                    .into_any_element()
            }
        }
    }

    /// Reads the branch of the session's folder when it is not read yet.
    pub(super) fn read_branch_if_stale(&mut self, cx: &mut Context<Self>) {
        if self.branch.read_for == self.folder {
            return;
        }
        self.branch.read_for = self.folder.clone();
        let Some(folder) = self.folder.clone() else {
            self.branch.name = None;
            self.branch.task = None;
            return;
        };
        let read = cx
            .background_executor()
            .spawn(async move { place::read_branch(&folder) });
        self.branch.task = Some(cx.spawn(async move |this, cx| {
            let name = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.branch.name != name {
                    this.branch.name = name;
                    cx.notify();
                }
            });
        }));
    }

    /// The quiet line under the card: computer, project folder, branch.
    pub(super) fn place_line(&self, look: &FieldLook) -> Option<AnyElement> {
        self.desk.current()?;
        let s = &self.strings.composer;
        // A long folder or branch name ends in an ellipsis instead of
        // running past the card's edge.
        let part = |icon: I, label: SharedString, show_name: bool| {
            let tip = label.clone();
            h_flex()
                .id(icon.path())
                .role(gpui_kit::Role::Label)
                .aria_value(label.clone())
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .min_w_0()
                .gap(r(6.))
                .items_center()
                .child(
                    Icon::new(icon)
                        .flex_shrink_0()
                        .size(r(13.))
                        .text_color(look.muted),
                )
                .when(show_name, |part| {
                    part.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(look.muted)
                            .child(label),
                    )
                })
        };
        let project = self.folder.as_deref().and_then(place::folder_name);
        let machine_only = project.is_none() && self.branch.name.is_none();
        Some(
            h_flex()
                .id("composer-place")
                .aria_label(s.place_label)
                .h(r(18.))
                .px(r(10.))
                .gap(r(18.))
                .items_center()
                .overflow_hidden()
                .font_family(ui_font())
                .text_size(r(size::CAPTION))
                .line_height(r(size::LINE))
                .child(part(I::HardDrive, s.this_computer.into(), machine_only).flex_shrink_0())
                .children(project.map(|name| part(I::Folder, name.into(), true)))
                .children(
                    self.branch
                        .name
                        .clone()
                        .map(|name| part(I::GitBranch, name.into(), true)),
                )
                .into_any_element(),
        )
    }
}
