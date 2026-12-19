//! WebDAV destination editor and pending-card receipt. The token lives only in the masked widget.
use super::super::publication::{Issue, Selection};
use super::*;
use gpui_kit::KeyDownEvent;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use navak_ipc::{PublicationRequest, PublicationStatus, SecretValue};

pub(super) struct Fields {
    url: Entity<InputState>,
    public: Entity<InputState>,
    token: Entity<InputState>,
}

impl Fields {
    fn new(
        status: &PublicationStatus,
        window: &mut Window,
        cx: &mut Context<KnowledgeView>,
    ) -> Self {
        let mut address = |value: Option<&str>| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("https://"));
            input.update(cx, |field, cx| {
                field.set_value(value.unwrap_or_default().to_owned(), window, cx)
            });
            input
        };
        let url = address(status.url.as_deref());
        let public = address(status.public_url.as_deref());
        let token = cx.new(|cx| InputState::new(window, cx).masked(true));
        url.update(cx, |input, cx| input.focus(window, cx));
        Self { url, public, token }
    }

    fn submit(self, window: &mut Window, cx: &mut App) -> PublicationRequest {
        let value = self.token.read(cx).value();
        let token = (!value.is_empty()).then(|| SecretValue::new(value.to_string()));
        self.token.update(cx, |f, cx| f.set_value("", window, cx));
        let public = self.public.read(cx).value().to_string();
        PublicationRequest::Configure {
            url: self.url.read(cx).value().to_string().trim().to_owned(),
            public_url: (!public.trim().is_empty()).then(|| public.trim().to_owned()),
            token,
        }
    }
}

#[derive(Clone, Copy)]
enum Press {
    Edit,
    Save,
    Cancel,
    Disable,
    Refresh,
    Hold,
    Outbox,
    Back,
}

impl KnowledgeView {
    pub(super) fn show_initial_destination(
        &mut self,
        request: RequestId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sheet) = &self.publication.sheet
            && sheet.ticket == request
            && let Some(status) = &sheet.status
            && status.url.is_none()
            && self.publication_fields.is_none()
        {
            self.publication_fields = Some(Fields::new(status, window, cx));
        }
    }

    pub(super) fn dismiss_publication(&mut self) {
        self.publication.sheet = None;
        self.publication_fields = None;
    }

    pub(super) fn open_publication(
        &mut self,
        selection: &Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.publication.sheet.is_some()
            || self.screen != Some(Screen::Artifacts)
            || self.artifacts.publication_selection().as_ref() != Some(selection)
        {
            return;
        }
        self.publication_fields = None;
        let request = self.publication.open(selection.clone());
        self.emit_all([request], cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn publication_press(
        &mut self,
        ticket: RequestId,
        press: Press,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screen != Some(Screen::Artifacts)
            || !self
                .publication
                .matches(ticket, self.artifacts.publication_selection().as_ref())
        {
            return;
        }
        let Some(sheet) = &self.publication.sheet else {
            return;
        };
        let ask = match press {
            Press::Back => {
                self.dismiss_publication();
                None
            }
            Press::Cancel => {
                self.publication_fields = None;
                None
            }
            Press::Outbox if sheet.held || sheet.issue == Some(Issue::Unsure) => {
                self.hide(window, cx);
                cx.emit(KnowledgeCommand::OpenOutbox);
                return;
            }
            _ if sheet.busy() || sheet.held => return,
            Press::Edit => {
                let Some(status) = &sheet.status else { return };
                self.publication_fields = Some(Fields::new(status, window, cx));
                cx.notify();
                return;
            }
            Press::Save => {
                let Some(fields) = self.publication_fields.take() else {
                    return;
                };
                self.publication.settings(fields.submit(window, cx))
            }
            Press::Disable if self.publication_fields.is_none() => {
                self.publication.settings(PublicationRequest::Disable)
            }
            Press::Refresh => self.publication.settings(PublicationRequest::Status),
            Press::Hold if self.publication_fields.is_none() => self.publication.hold(),
            _ => return,
        };
        self.emit_all(ask, cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }
}

pub(super) fn render(
    this: &KnowledgeView,
    t: &NavakTokens,
    focused: bool,
    window: &Window,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let Some(sheet) = this.publication.sheet.as_ref() else {
        return div().into_any_element();
    };
    let s = &this.strings.knowledge.artifacts.publication;
    let shared = &this.strings.knowledge;
    let ticket = sheet.ticket;
    let button =
        |id: &'static str, label: &'static str, kind: ActionKind, press: Press, enabled: bool| {
            let view = cx.entity();
            frame::styled_button(
                t,
                cx,
                Button::new(id),
                label,
                None,
                kind,
                frame::Stance::enabled(enabled),
            )
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| {
                    this.publication_press(ticket, press, window, cx)
                })
            })
        };
    let back = cx.entity();
    let header = frame::header_bar()
        .child(frame::header_icon(
            t,
            gpui_kit::assets::IconName::CloudUpload,
        ))
        .child(frame::title(t, s.title))
        .child(frame::panel_key(t, "Esc"))
        .child(
            Button::new("artifact-pub-back")
                .small()
                .ghost()
                .icon(gpui_kit::component::IconName::ArrowLeft)
                .accessibility_label(s.back)
                .tooltip(s.back)
                .on_click(move |_, window, cx| {
                    back.update(cx, |this, cx| {
                        this.publication_press(ticket, Press::Back, window, cx)
                    })
                }),
        );
    let mut body = frame::scroll_body("artifact-publication")
        .px(px_rems(frame::PAD_PX))
        .gap(px_rems(8));
    if let Some(detail) = &this.artifacts.detail {
        body = body.child(frame::body(
            t,
            format!("{} · v{}", detail.item.title, detail.version),
        ));
    }
    if let Some(issue) = sheet.issue {
        let message = match issue {
            Issue::Unsupported => shared.unsupported,
            Issue::Settings => s.invalid,
            Issue::Changed => s.changed,
            Issue::Failed => s.failed,
            Issue::Unsure => s.unsure,
        };
        body = body.child(frame::notice_row(
            t,
            "publication-error",
            frame::Tone::Failure,
            message,
        ));
    }
    if sheet.held || sheet.issue == Some(Issue::Unsure) {
        if sheet.held {
            body = body.child(frame::notice_row(
                t,
                "publication-held",
                frame::Tone::Note,
                s.held,
            ));
        }
        body = body.child(button(
            "publication-queue",
            s.outbox,
            ActionKind::Primary,
            Press::Outbox,
            true,
        ));
    }
    if sheet.busy() {
        body = body.child(frame::quiet(t, s.waiting));
    } else if let Some(f) = &this.publication_fields {
        for (label, field) in [
            (s.upload, &f.url),
            (s.public, &f.public),
            (s.token, &f.token),
        ] {
            body = body.child(
                v_flex()
                    .gap(px_rems(3))
                    .child(frame::quiet(t, label))
                    .child(Input::new(field).aria_label(label).small()),
            );
        }
        if sheet.status.as_ref().is_some_and(|v| v.has_token) {
            body = body.child(frame::quiet(t, s.keep));
        }
        let actions = h_flex()
            .gap(px_rems(8))
            .child(button(
                "publication-save",
                s.save,
                ActionKind::Primary,
                Press::Save,
                true,
            ))
            .child(button(
                "publication-cancel",
                shared.artifacts.cancel,
                ActionKind::Quiet,
                Press::Cancel,
                true,
            ));
        body = body.child(actions);
    } else if !sheet.held {
        if let Some(status) = &sheet.status {
            if let Some(url) = &status.url {
                body = body
                    .child(frame::quiet(t, s.upload))
                    .child(frame::body(t, crate::outbox::visible(url)));
                if let Some(public) = &status.public_url {
                    body = body
                        .child(frame::quiet(t, s.public))
                        .child(frame::body(t, crate::outbox::visible(public)));
                }
                body = body.child(frame::quiet(
                    t,
                    if status.has_token { s.ready } else { s.missing },
                ));
            } else {
                body = body.child(frame::quiet(t, s.off));
            }
            if sheet.selection.session.is_none() || sheet.selection.item.is_none() {
                body = body.child(frame::quiet(t, s.pick));
            } else if sheet.can_hold() {
                body = body.child(button(
                    "publication-hold",
                    s.prepare,
                    ActionKind::Primary,
                    Press::Hold,
                    true,
                ));
            }
            body = body.child(button(
                "publication-edit",
                s.settings,
                ActionKind::Quiet,
                Press::Edit,
                true,
            ));
            if status.url.is_some() {
                body = body.child(button(
                    "publication-disable",
                    s.disable,
                    ActionKind::Ghost,
                    Press::Disable,
                    true,
                ));
            }
        } else if sheet.issue != Some(Issue::Unsupported) {
            body = body.child(button(
                "publication-refresh",
                s.retry,
                ActionKind::Quiet,
                Press::Refresh,
                true,
            ));
        }
    }
    let editing = this.publication_fields.is_some();
    let (outer, card) = frame::frame(
        t,
        "knowledge-panel",
        s.title,
        card_width(window),
        focused,
        true,
    );
    outer
        .track_focus(&this.focus_handle)
        .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                if !event.is_held {
                    this.publication_press(
                        ticket,
                        if editing { Press::Cancel } else { Press::Back },
                        window,
                        cx,
                    );
                }
                cx.stop_propagation();
            }
        }))
        .child(card.child(header).child(body))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{TestAppContext, WindowOptions};
    use navak_ipc::{ArtifactLibraryReply, PublicationReply};

    #[gpui_kit::test]
    fn publication_keys_and_secret_field_lifetime(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                crate::theme::install(
                    crate::theme::embedded_themes().unwrap(),
                    crate::theme::ThemeChoice::Dark,
                    crate::theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                cx.new(|cx| {
                    KnowledgeView::new(crate::i18n::Language::English.strings(), window, cx)
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.screen = Some(Screen::Artifacts);
                let list = this
                    .artifacts
                    .open(Some(SessionId("demo".into())))
                    .remove(0);
                this.artifacts.answer(
                    list.request,
                    Ok(PanelReply::Artifacts(Box::new(
                        ArtifactLibraryReply::Page {
                            items: vec![],
                            next: None,
                        },
                    ))),
                );
                window.focus(&this.focus_handle, cx);
            });
            window.render_frame(cx);
            window.press("p", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let ready = || PublicationStatus {
            url: Some("https://example.test/dav/".into()),
            public_url: None,
            has_token: true,
        };
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                let ticket = this.publication.sheet.as_ref().unwrap().ticket;
                this.publication.answer(
                    ticket,
                    Ok(PanelReply::Publication(PublicationReply::Settings(ready()))),
                );
                this.publication_press(ticket, Press::Edit, window, cx);
                let field = this.publication_fields.as_ref().unwrap().token.clone();
                assert!(field.read(cx).presentation().is_masked());
                field.update(cx, |s, cx| s.set_value("fixture-field-only", window, cx));
                this.publication_press(ticket, Press::Save, window, cx);
                assert!(this.publication_fields.is_none() && field.read(cx).value().is_empty());
                // Reopening the editor creates fresh widgets, including a blank token.
                this.dismiss_publication();
                let selection = this.artifacts.publication_selection().unwrap();
                this.open_publication(&selection, window, cx);
                let ticket = this.publication.sheet.as_ref().unwrap().ticket;
                this.publication.answer(
                    ticket,
                    Ok(PanelReply::Publication(PublicationReply::Settings(ready()))),
                );
                this.publication_press(ticket, Press::Edit, window, cx);
                let field = this.publication_fields.as_ref().unwrap().token.clone();
                assert!(field.read(cx).value().is_empty());
                field.update(cx, |s, cx| {
                    s.set_value("fixture-cancelled", window, cx);
                    s.focus(window, cx);
                });
            });
            window.render_frame(cx);
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, _| v.publication_fields.is_none()
            && v.publication.sheet.is_some()));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, _| v.publication.sheet.is_none()
            && v.screen == Some(Screen::Artifacts)));
    }
}
