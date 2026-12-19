//! The feed's side of masked secrets: the labels under a row that show a
//! secret on request, the palette commands, and keeping the masking in step
//! with the window's setting. What is masked and for how long a secret
//! shows is decided in `crate::secrets`, without a window.

use std::time::Instant;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Subscription, Window,
};

use super::row::caption;
use super::{FeedCopySecret, FeedHideSecrets, FeedRevealSecret, FeedToggleRedaction, FeedView};
use crate::feed::EntryId;
use crate::i18n::Strings;
use crate::secrets::{Masker, Redaction};
use crate::theme::NavakTokens;

/// The masker the window's setting asks for now.
pub(super) fn current_masker(strings: &'static Strings, cx: &App) -> Masker {
    Redaction::feed_masker(cx, strings.secrets.lang)
}

/// Follows the setting, and hides shown secrets when the window loses
/// focus.
pub(super) fn subscribe(window: &mut Window, cx: &mut Context<FeedView>) -> Vec<Subscription> {
    vec![
        cx.observe_global::<Redaction>(|this, cx| this.follow_setting(cx)),
        cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() && this.reveals.hide_all() {
                cx.notify();
            }
        }),
    ]
}

impl FeedView {
    /// Masks again, or stops masking, after the setting changed.
    fn follow_setting(&mut self, cx: &mut Context<Self>) {
        let masker = current_masker(self.strings, cx);
        if masker == self.masker {
            return;
        }
        if masker.is_on() {
            crate::secrets::warm(self.strings.secrets.lang);
        }
        self.masks.set_on(masker.is_on());
        self.masker = masker;
        self.masks.clear();
        self.whole_masks.borrow_mut().clear();
        self.reveals.hide_all();
        // The markdown states hold the old texts.
        self.texts.clear();
        let len = self.model.feed().len();
        self.list_state.remeasure_items(0..len);
        cx.notify();
    }

    /// The labels of the secrets row `id` hides; `None` when it hides
    /// none.
    pub(super) fn secret_strip(
        &self,
        t: &NavakTokens,
        id: EntryId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let secrets = self.masks.secrets(id);
        if secrets.is_empty() {
            return None;
        }
        let s = &self.strings.secrets;
        let mut strip = h_flex()
            .flex_wrap()
            .gap(t.space.xs)
            .py(t.space.xs)
            .items_center()
            .child(caption(t, s.hidden, t.text.tertiary));
        for (n, secret) in secrets.iter().enumerate() {
            let key = SharedString::from(format!("secret-{}-{n}", id.get()));
            if self.reveals.is_shown(id, n) {
                let value = secret.value.clone();
                strip = strip.child(
                    Button::new(key.clone())
                        .ghost()
                        .xsmall()
                        .icon(IconName::EyeOff)
                        .label(secret.value.clone())
                        .tooltip(s.hide)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_secret(id, n, cx);
                        })),
                );
                strip = strip.child(
                    Button::new(SharedString::from(format!("{key}-copy")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Copy)
                        .label(s.copy_value)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                        }),
                );
            } else {
                strip = strip.child(
                    Button::new(key)
                        .ghost()
                        .xsmall()
                        .icon(IconName::Eye)
                        .label(secret.label.clone())
                        .tooltip(s.show)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_secret(id, n, cx);
                        })),
                );
            }
        }
        Some(strip.into_any_element())
    }

    /// Shows secret `n` of row `id`, or hides it.
    fn toggle_secret(&mut self, id: EntryId, n: usize, cx: &mut Context<Self>) {
        if self.reveals.toggle(id, n, Instant::now()) {
            self.schedule_expiry(cx);
        }
        self.remeasure(id);
        cx.notify();
    }

    fn remeasure(&self, id: EntryId) {
        if let Some(index) = self.model.feed().index_of(id) {
            self.list_state.remeasure_items(index..index + 1);
        }
    }

    /// Wakes when the next shown secret's time is up and hides it.
    fn schedule_expiry(&mut self, cx: &mut Context<Self>) {
        let Some(due) = self.reveals.next_expiry() else {
            self.reveal_timer = None;
            return;
        };
        let wait = due.saturating_duration_since(Instant::now());
        self.reveal_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                if this.reveals.expire(Instant::now()) {
                    let len = this.model.feed().len();
                    this.list_state.remeasure_items(0..len);
                    cx.notify();
                }
                this.schedule_expiry(cx);
            });
        }));
    }

    /// Shows the next hidden secret of the row under the cursor.
    pub fn reveal_secret(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self
            .cursor_row()
            .and_then(|row| self.model.feed().id_at(row))
        else {
            return false;
        };
        let count = self.masks.secrets(id).len();
        let Some(n) = self.reveals.next_hidden(id, count) else {
            return false;
        };
        self.toggle_secret(id, n, cx);
        true
    }

    /// Copies the value of the secret shown last in the row under the
    /// cursor: the explicit copy of a value, apart from copying text.
    pub fn copy_secret(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self
            .cursor_row()
            .and_then(|row| self.model.feed().id_at(row))
        else {
            return false;
        };
        let Some(secret) = self
            .reveals
            .latest(id)
            .and_then(|n| self.masks.secrets(id).get(n))
        else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(secret.value.clone()));
        true
    }

    /// Hides every shown secret.
    pub fn hide_secrets(&mut self, cx: &mut Context<Self>) {
        if self.reveals.hide_all() {
            let len = self.model.feed().len();
            self.list_state.remeasure_items(0..len);
            cx.notify();
        }
        self.reveal_timer = None;
    }

    pub(super) fn reveal_secret_action(
        &mut self,
        _: &FeedRevealSecret,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_secret(cx);
    }

    pub(super) fn copy_secret_action(
        &mut self,
        _: &FeedCopySecret,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_secret(cx);
    }

    pub(super) fn hide_secrets_action(
        &mut self,
        _: &FeedHideSecrets,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hide_secrets(cx);
    }

    /// Switches masking for every feed of the window, for this run.
    pub(super) fn toggle_redaction_action(
        &mut self,
        _: &FeedToggleRedaction,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on = Redaction::is_on(cx);
        let known = Redaction::known(cx);
        cx.set_global(Redaction { on: !on, known });
    }
}
