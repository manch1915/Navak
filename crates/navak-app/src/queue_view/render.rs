//! How the queue looks, and the field's keys that reach it.

use gpui_kit::assets::IconName as I;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, px,
};

use super::{
    DOCK_CONTEXT, QueueEdit, QueueFocus, QueueResume, QueueTakeBack, QueueView,
    ToggleEnterDuringTurn,
};
use crate::composer_view::look::{self, FieldLook, r, size};
use crate::engine::ActionError;
use crate::i18n::Strings;
use crate::queue::{Board, Card, Notice, OpKind, Stage, Stop};
use crate::theme::{ActiveTokens as _, TextRoleStyle as _, ui_font};

/// The sentence for `notice`, and whether it is an error.
pub fn notice_text(strings: &'static Strings, notice: Notice) -> (SharedString, bool) {
    let s = &strings.queue;
    match notice {
        Notice::CannotSteerCommand => (s.cannot_steer_command.into(), false),
        Notice::Failed(OpKind::TakeBack, ActionError::Busy) => (s.taken_meanwhile.into(), true),
        Notice::Failed(OpKind::TakeBack, error) if Board::may_have_happened(error) => {
            (s.take_back_unknown.into(), true)
        }
        Notice::Failed(OpKind::Edit, ActionError::Busy | ActionError::NotFound) => {
            (s.edit_in_field.into(), true)
        }
        Notice::EditInField => (s.edit_in_field.into(), true),
        Notice::FilesLeft(n) => (s.files_left.replace("{n}", &n.to_string()).into(), true),
        Notice::ReadFailed(error) => (
            format!("{} {}", s.failed_read, reason(strings, error)).into(),
            true,
        ),
        Notice::Failed(kind, error) => {
            let what = match kind {
                OpKind::Edit => s.failed_edit,
                OpKind::Move => s.failed_move,
                OpKind::Cancel => s.failed_remove,
                OpKind::TakeBack => s.failed_take_back,
                OpKind::Steer => s.failed_steer,
                OpKind::Resume => s.failed_resume,
                OpKind::Stop => s.failed_stop,
            };
            (format!("{what} {}", reason(strings, error)).into(), true)
        }
    }
}

fn reason(strings: &'static Strings, error: ActionError) -> &'static str {
    match error {
        ActionError::Busy => strings.reason_busy,
        ActionError::NotFound => strings.reason_not_found,
        ActionError::Rejected => strings.reason_rejected,
        ActionError::Unavailable => strings.reason_unavailable,
        ActionError::Failed
        | ActionError::Unknown
        | ActionError::TooLarge
        | ActionError::Lost
        | ActionError::IdTaken
        | ActionError::PickUnsupported
        | ActionError::PickExpired => strings.reason_failed,
    }
}

/// The label of a card's stage.
pub fn stage_label(strings: &Strings, stage: Stage) -> &'static str {
    match stage {
        Stage::AfterTurn => strings.queue.after_turn,
        Stage::Steer => strings.queue.steer_waiting,
        Stage::Steered => strings.queue.steered,
    }
}

/// The first line of a text, as a card shows it; the rest is cut by the
/// row's ellipsis.
fn first_line(text: &str) -> SharedString {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    // Long lines are cut here, so layout never measures a megabyte.
    let end = line
        .char_indices()
        .nth(300)
        .map_or(line.len(), |(at, _)| at);
    SharedString::from(line[..end].trim().to_owned())
}

/// What a waiting message says at its row's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowNote {
    /// The first message waiting while a turn runs: it goes next.
    BehindTurn,
    /// The first message waiting with no turn running.
    AfterTurn,
    /// A message marked to go into the turn.
    Steer,
    /// A message written into the turn.
    Steered,
}

/// The note of a card in `stage`; `first` when no waiting card is above
/// it. Only the first waiting card is labelled, so a long queue reads as a
/// list, not a column of the same words.
pub fn row_note(stage: Stage, first: bool, turn: bool) -> Option<RowNote> {
    match stage {
        Stage::Steer => Some(RowNote::Steer),
        Stage::Steered => Some(RowNote::Steered),
        Stage::AfterTurn if !first => None,
        Stage::AfterTurn if turn => Some(RowNote::BehindTurn),
        Stage::AfterTurn => Some(RowNote::AfterTurn),
    }
}

fn row_note_text(strings: &Strings, note: RowNote) -> &'static str {
    match note {
        RowNote::BehindTurn => strings.queue.behind_turn,
        RowNote::AfterTurn => strings.queue.after_turn,
        RowNote::Steer => strings.queue.steer_waiting,
        RowNote::Steered => strings.queue.steered,
    }
}

fn kbd(look: &FieldLook, label: &'static str) -> Kbd {
    Kbd::label(label)
        .bg(look.canvas)
        .border_1()
        .border_color(look.line_strong)
        .text_color(look.muted)
        .rounded(px(4.))
}

fn caption(look: &FieldLook) -> Div {
    div()
        .text_size(r(size::CAPTION))
        .line_height(r(size::LINE))
        .text_color(look.muted)
}

/// A line of the queue inside the card: one height for every kind.
fn line(look: &FieldLook) -> Div {
    h_flex()
        .w_full()
        .h(r(look::QUEUE_ROW_H))
        .px(r(8.))
        .gap(r(10.))
        .items_center()
        .rounded(r(look::CHIP_RADIUS))
        .text_size(r(size::ROW))
        .line_height(r(size::LINE))
        .text_color(look.text2)
        .min_w_0()
}

impl QueueView {
    fn card_row(
        &self,
        card: &Card,
        selected: bool,
        note: Option<RowNote>,
        look: &FieldLook,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.strings.queue;
        let id = card.id;
        let key = id.0 as usize;
        let busy = self.board.is_busy(id);
        let view = cx.entity();
        if let Some(editing) = self.editing.as_ref().filter(|editing| editing.card == id) {
            let save = view.clone();
            let cancel = view;
            return v_flex()
                .key_context("QueueEdit")
                .on_action(cx.listener(Self::cancel_edit))
                .w_full()
                .my(r(2.))
                .rounded(r(10.))
                .bg(look.canvas)
                .border_1()
                .border_color(look.focus)
                .child(
                    Textarea::new(&editing.input)
                        .appearance(false)
                        .aria_label(s.edit)
                        .w_full()
                        .px(r(10.))
                        .pt(r(6.))
                        .text_size(r(size::ROW))
                        .line_height(r(size::LINE))
                        .text_color(look.text),
                )
                .child(
                    h_flex()
                        .gap(r(6.))
                        .px(r(6.))
                        .py(r(4.))
                        .justify_end()
                        .child(
                            Button::new(("queue-cancel-edit", key))
                                .ghost()
                                .xsmall()
                                .label(s.cancel)
                                .child(kbd(look, "Esc"))
                                .on_click(move |_, window, cx| {
                                    cancel.update(cx, |this, cx| {
                                        this.editing = None;
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new(("queue-save", key))
                                .xsmall()
                                .label(s.save)
                                .child(kbd(look, "Enter"))
                                .on_click(move |_, window, cx| {
                                    save.update(cx, |this, cx| this.save_edit(window, cx));
                                }),
                        ),
                )
                .into_any_element();
        }
        let (icon, icon_color) = match card.stage {
            Stage::AfterTurn => (Icon::new(I::CircleDashed), look.muted),
            Stage::Steer | Stage::Steered => (Icon::new(I::CornerDownRight), look.accent_text),
        };
        let note = note.map(|note| {
            let steer = matches!(note, RowNote::Steer | RowNote::Steered);
            caption(look)
                .flex_shrink_0()
                .when(steer, |label| label.text_color(look.accent_text))
                .child(row_note_text(self.strings, note))
        });
        let files = (card.attachments > 0).then(|| {
            caption(look)
                .flex_shrink_0()
                .tabular_figures()
                .child(s.files.replace("{n}", &card.attachments.to_string()))
        });
        let actions = h_flex()
            .flex_shrink_0()
            .gap(r(2.))
            .when(card.stage == Stage::AfterTurn, |row| {
                let view = view.clone();
                row.child(
                    Button::new(("queue-steer", key))
                        .ghost()
                        .xsmall()
                        .label(s.steer)
                        .tooltip(s.steer_explained)
                        .disabled(busy || !card.can_steer())
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| this.steer(id, cx));
                        }),
                )
            })
            .when(card.is_waiting(), |row| {
                let edit = view.clone();
                let remove = view.clone();
                row.child(
                    Button::new(("queue-edit", key))
                        .ghost()
                        .xsmall()
                        .label(s.edit)
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            edit.update(cx, |this, cx| this.edit(id, window, cx));
                        }),
                )
                .child(
                    Button::new(("queue-remove", key))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(s.remove)
                        .disabled(busy)
                        .on_click(move |_, _, cx| {
                            remove.update(cx, |this, cx| this.remove(id, cx));
                        }),
                )
            });
        // The actions come up over the row's end under the pointer or with
        // the row selected; at rest the row is the message and its note.
        let group: SharedString = format!("queue-row-{key}").into();
        let actions = div()
            .absolute()
            .top_0()
            .right(r(2.))
            .h_full()
            .flex()
            .items_center()
            .pl(r(8.))
            .rounded(r(look::CHIP_RADIUS))
            .bg(look.raised)
            .when(!selected, |actions| {
                actions
                    .opacity(0.)
                    .group_hover(group.clone(), |style| style.opacity(1.))
            })
            .child(actions);
        let select = view;
        line(look)
            .id(("queue-card", key))
            .group(group)
            .relative()
            .when(selected, |row| row.bg(look.raised).text_color(look.text))
            .when(busy, |row| row.opacity(0.6))
            .on_click(move |_, window, cx| {
                select.update(cx, |this, cx| {
                    this.board.select(id);
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                });
            })
            .child(icon.size(r(13.)).text_color(icon_color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(first_line(&card.text)),
            )
            .children(files)
            .children(note)
            .child(actions)
            .into_any_element()
    }

    /// A line while a stop is under way or did not take: a running turn
    /// itself is said by the feed and the field's stop button.
    fn turn_strip(&self, look: &FieldLook) -> Option<AnyElement> {
        if !self.board.has_turn() {
            return None;
        }
        let s = &self.strings.queue;
        let text = match self.board.stop_state()? {
            Stop::Asked | Stop::Requested => s.stopping,
            Stop::TimedOut => s.stop_timed_out,
        };
        Some(
            line(look)
                .child(Icon::new(I::Square).size(r(12.)).text_color(look.muted))
                .child(caption(look).truncate().child(text))
                .into_any_element(),
        )
    }

    /// The hold of a subscription limit: no "Continue" here, since only the
    /// limit's reset or fresh data lets the queue go on.
    fn limit_strip(&self, look: &FieldLook) -> Option<AnyElement> {
        if !self.board.shows_limit_hold() {
            return None;
        }
        let s = &self.strings.limits;
        let text = match self.board.limit_hold() {
            Some(hold) => crate::limits::words::hold(
                s,
                hold,
                crate::limits::view::now_ms(),
                &jiff::tz::TimeZone::system(),
            ),
            None => s.hold_unknown.to_owned(),
        };
        Some(
            line(look)
                .id("queue-limit-hold")
                .child(
                    Icon::new(IconName::Pause)
                        .size(r(13.))
                        .text_color(look.amber),
                )
                .child(
                    caption(look)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .tabular_figures()
                        .text_color(look.amber)
                        .child(text),
                )
                .into_any_element(),
        )
    }

    fn pause_strip(&self, look: &FieldLook, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.board.shows_pause() {
            return None;
        }
        let s = &self.strings.queue;
        let view = cx.entity();
        Some(
            line(look)
                .pr(r(2.))
                .child(
                    Icon::new(IconName::Pause)
                        .size(r(13.))
                        .text_color(look.amber),
                )
                .child(
                    caption(look)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(look.amber)
                        .child(if self.board.is_waiting_for_slot() {
                            s.waiting_for_slot
                        } else {
                            s.paused
                        }),
                )
                .child(
                    Button::new("queue-resume")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Play)
                        .label(s.resume)
                        .child(kbd(look, "Ctrl Shift Enter"))
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.resume(cx);
                            });
                        }),
                )
                .into_any_element(),
        )
    }

    fn hints(&self, look: &FieldLook) -> Div {
        let s = &self.strings.queue;
        let pairs: [(&'static str, &'static str); 6] = [
            ("↑ ↓", s.hint_select),
            ("Alt ↑ ↓", s.hint_move),
            ("Enter", s.edit),
            ("Del", s.remove),
            ("Ctrl Enter", s.steer),
            ("Esc", s.hint_back),
        ];
        h_flex()
            .flex_wrap()
            .gap_x(r(14.))
            .gap_y(r(4.))
            .px(r(8.))
            .pt(r(4.))
            .pb(r(2.))
            .children(pairs.into_iter().map(|(keys, what)| {
                h_flex()
                    .gap(r(6.))
                    .items_center()
                    .child(kbd(look, keys))
                    .child(caption(look).child(what))
            }))
    }
}

impl Render for QueueView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.settle_later(window, cx);
        if self.board.session().is_some()
            && let Some(probe) = &self.probe
        {
            probe.start(cx.entity(), window);
        }
        let t = *cx.tokens();
        let look = FieldLook::of(&t);
        let root = div()
            .id("queue")
            .key_context(DOCK_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_previous))
            .on_action(cx.listener(Self::on_next))
            .on_action(cx.listener(Self::on_back))
            .on_action(cx.listener(|this, action, window, cx| {
                if this.editing.is_none() {
                    this.on_move_up(action, window, cx);
                }
            }))
            .on_action(cx.listener(|this, action, window, cx| {
                if this.editing.is_none() {
                    this.on_move_down(action, window, cx);
                }
            }))
            .on_action(cx.listener(|this, action: &QueueEdit, window, cx| {
                if this.editing.is_none() {
                    this.on_edit(action, window, cx);
                }
            }))
            .on_action(cx.listener(Self::on_remove))
            .on_action(cx.listener(Self::on_steer))
            .on_action(cx.listener(Self::on_resume))
            .w_full()
            .flex_shrink_0();
        if !self.board.shows_anything() {
            return root;
        }
        let focused = self.has_focus(window, cx);
        let notice = self.board.notice().map(|notice| {
            let (text, error) = notice_text(self.strings, notice);
            caption(&look)
                .px(r(8.))
                .py(r(3.))
                .when(error, |line| line.text_color(look.red))
                .child(text)
        });
        let range = self.board.visible();
        let len = self.board.cards().len();
        let selected = focused
            .then(|| self.board.selected().map(|card| card.id))
            .flatten();
        let turn = self.board.has_turn();
        // The first card still waiting for the turn, shown or not.
        let first_waiting = self
            .board
            .cards()
            .iter()
            .find(|card| card.stage == Stage::AfterTurn)
            .map(|card| card.id);
        let cards: Vec<Card> = self.board.cards()[range.clone()].to_vec();
        let rows: Vec<AnyElement> = cards
            .iter()
            .map(|card| {
                let note = row_note(card.stage, first_waiting == Some(card.id), turn);
                self.card_row(card, selected == Some(card.id), note, &look, cx)
            })
            .collect();
        let s = &self.strings.queue;
        let more = |n: usize, text: &'static str| {
            (n > 0).then(|| {
                caption(&look)
                    .px(r(31.))
                    .h(r(20.))
                    .tabular_figures()
                    .child(text.replace("{n}", &n.to_string()))
            })
        };
        let above = more(range.start, s.more_above);
        let below = more(len - range.end, s.more_below);
        let pause = self.pause_strip(&look, cx);
        let limit = self.limit_strip(&look);
        let turn_line = self.turn_strip(&look);
        let hints = (focused && self.editing.is_none() && len > 0).then(|| self.hints(&look));
        // Inside the field's card, over the text: a hairline parts the
        // queue from what is being written.
        root.font_family(ui_font())
            .border_b_1()
            .border_color(look.line)
            .child(
                v_flex()
                    .w_full()
                    .px(r(8.))
                    .pt(r(6.))
                    .pb(r(4.))
                    .children(notice)
                    .children(limit)
                    .children(pause)
                    .children(above)
                    .children(rows)
                    .children(below)
                    .children(hints)
                    .children(turn_line),
            )
    }
}

/// The field's queue keys on `element`, which holds the message field: each
/// passes the key on when the queue has nothing to do with it.
pub fn field_keys(queue: &Entity<QueueView>, element: Div) -> Div {
    let take_back = queue.clone();
    let focus = queue.clone();
    let resume = queue.clone();
    let toggle = queue.clone();
    element
        .on_action(
            move |_: &QueueTakeBack, window: &mut Window, cx: &mut App| {
                if !take_back.update(cx, |this, cx| this.take_back(window, cx)) {
                    cx.propagate();
                }
            },
        )
        .on_action(move |_: &QueueFocus, window: &mut Window, cx: &mut App| {
            if !focus.update(cx, |this, cx| this.enter_cards(window, cx)) {
                cx.propagate();
            }
        })
        .on_action(move |_: &QueueResume, _: &mut Window, cx: &mut App| {
            if !resume.update(cx, |this, cx| this.resume(cx)) {
                cx.propagate();
            }
        })
        .on_action(
            move |_: &ToggleEnterDuringTurn, _: &mut Window, cx: &mut App| {
                toggle.update(cx, |this, cx| this.toggle_enter_during_turn(cx));
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_waiting_message_and_the_steered_ones_carry_a_note() {
        assert_eq!(
            row_note(Stage::AfterTurn, true, true),
            Some(RowNote::BehindTurn)
        );
        assert_eq!(
            row_note(Stage::AfterTurn, true, false),
            Some(RowNote::AfterTurn)
        );
        assert_eq!(row_note(Stage::AfterTurn, false, true), None);
        assert_eq!(row_note(Stage::Steer, false, true), Some(RowNote::Steer));
        assert_eq!(
            row_note(Stage::Steered, false, true),
            Some(RowNote::Steered)
        );
    }
}
