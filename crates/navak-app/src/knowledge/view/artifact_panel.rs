//! Artifact library inside the shared knowledge card.

use super::super::artifacts::Diagram;
use super::*;
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::{KeyDownEvent, Stateful};

#[derive(Clone, Copy)]
enum Action {
    Library,
    Bin,
    Open(usize),
    Back,
    Previous,
    Next,
    Compare,
    Diagram,
    RetryDiagram,
    DocumentPage(bool),
    Export,
    Recycle,
}

impl KnowledgeView {
    /// Attach a host-supplied panel to the currently selected artifact version.
    /// The returned entity emits the user's button actions to the host.
    ///
    /// # Errors
    /// Returns the contract error for a malformed or oversized panel.
    pub fn set_plugin_panel(
        &mut self,
        session: Option<SessionId>,
        artifact: String,
        version: u32,
        tree: Option<navak_plugins::PanelTree>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<Entity<crate::plugin_panel::PluginPanel>>, navak_plugins::PanelError> {
        let key = super::super::publication::Selection {
            session,
            item: Some((artifact, version)),
        };
        if self.screen != Some(Screen::Artifacts)
            || self.artifacts.publication_selection().as_ref() != Some(&key)
        {
            return Ok(None);
        }
        let panel = tree
            .map(|tree| {
                crate::plugin_panel::PluginPanel::new_panel(
                    tree,
                    self.strings.secrets.lang,
                    window,
                    cx,
                )
            })
            .transpose()?;
        self.plugin_panel = panel.clone().map(|view| (key, view));
        cx.notify();
        Ok(panel)
    }

    pub(crate) fn follow_artifacts(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        if let Some(request) = self.artifacts.follow(session) {
            self.plugin_panel = None;
            self.dismiss_publication();
            self.emit_all([request], cx);
            cx.notify();
        }
    }

    fn artifact_action(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.publication.sheet.is_some() {
            return;
        }
        let library = &mut self.artifacts;
        let ask = match action {
            Action::Library if library.trash => Some(library.toggle_trash()),
            Action::Bin if !library.trash => Some(library.toggle_trash()),
            Action::Library | Action::Bin => None,
            Action::Open(index) => library.open_item(index),
            Action::Back => {
                library.back();
                None
            }
            Action::Previous => library.adjacent(false),
            Action::Next => library.adjacent(true),
            Action::Compare => library.compare(),
            Action::Diagram => library.toggle_diagram(),
            Action::RetryDiagram => library.retry_diagram(),
            Action::DocumentPage(forward) => library.turn_page(forward),
            Action::Export => library.export_source(),
            Action::Recycle => library.recycle(),
        };
        if !matches!(action, Action::Export) && (ask.is_some() || matches!(action, Action::Back)) {
            self.artifact_scroll
                .set_offset(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)));
        }
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn artifact_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if !self.focus_handle.is_focused(window) {
            if self.focus_handle.contains_focused(window, cx)
                && !event.keystroke.modifiers.modified()
            {
                match key {
                    "down" if self.artifacts.detail.is_none() => {
                        window.focus(&self.focus_handle, cx)
                    }
                    "escape" => self.close(window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }
            return;
        }
        if key == "s"
            && event.keystroke.modifiers == gpui_kit::Modifiers::control()
            && self.artifacts.detail.is_some()
        {
            if !event.is_held {
                self.choose_export_format(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        if key == "p" {
            if !event.is_held
                && let Some(selection) = self.artifacts.publication_selection()
            {
                self.open_publication(&selection, window, cx);
            }
            cx.stop_propagation();
            return;
        }
        let library = &self.artifacts;
        match key {
            "escape" => self.close(window, cx),
            "pageup" | "pagedown" if library.detail.as_ref().is_some_and(|d| d.page.is_some()) => {
                if !event.is_held {
                    self.artifact_action(Action::DocumentPage(key == "pagedown"), cx);
                }
            }
            "up" | "down" | "pageup" | "pagedown" if library.detail.is_some() => {
                let delta = match key {
                    "up" => 30.,
                    "down" => -30.,
                    "pageup" => 200.,
                    _ => -200.,
                };
                let mut offset = self.artifact_scroll.offset();
                offset.y += gpui_kit::px(delta);
                self.artifact_scroll.set_offset(offset);
                cx.notify();
            }
            "up" | "down" => self.move_by(if key == "up" { -1 } else { 1 }, cx),
            "left" => self.artifact_action(Action::Previous, cx),
            "right" => self.artifact_action(Action::Next, cx),
            "enter" if library.detail.is_none() && !library.trash => {
                self.artifact_action(Action::Open(library.cursor), cx);
            }
            "enter" if library.trash => {
                if !event.is_held {
                    self.artifact_action(Action::Recycle, cx);
                }
            }
            "delete" if !library.trash => {
                if !event.is_held {
                    self.artifact_action(Action::Recycle, cx);
                }
            }
            "i" if library.detail.as_ref().is_some_and(|d| {
                matches!(d.item.kind.as_str(), "html" | "markdown" | "mermaid")
            }) =>
            {
                if !event.is_held {
                    self.artifact_action(Action::Diagram, cx);
                }
            }
            "r" if matches!(library.diagram, Diagram::Failed(_)) => {
                if !event.is_held {
                    self.artifact_action(Action::RetryDiagram, cx);
                }
            }
            "space" if library.detail.is_some() => {
                if !event.is_held {
                    self.artifact_action(Action::Compare, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

fn icon(
    t: &NavakTokens,
    id: &'static str,
    symbol: impl Into<gpui_kit::component::Icon>,
    label: &'static str,
    action: Action,
    enabled: bool,
    cx: &mut Context<KnowledgeView>,
) -> Stateful<Div> {
    let view = cx.entity();
    frame::icon_action(
        t,
        id,
        symbol,
        label,
        None,
        ActionKind::Ghost,
        frame::Stance::enabled(enabled),
    )
    .when(enabled, |button| {
        button.on_click(move |_, window, cx| {
            view.update(cx, |this, cx| {
                window.focus(&this.focus_handle, cx);
                if matches!(action, Action::Export) {
                    this.choose_export_format(window, cx);
                } else {
                    this.artifact_action(action, cx);
                }
            });
        })
    })
}

pub(super) fn render(
    this: &mut KnowledgeView,
    t: &NavakTokens,
    focused: bool,
    window: &Window,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    this.signal_artifact_frame(window, cx);
    let strings = &this.strings.knowledge;
    let s = &strings.artifacts;
    let reading_document = this
        .artifacts
        .detail
        .as_ref()
        .is_some_and(|detail| detail.page.is_some());
    let width = if reading_document {
        let available =
            f32::from(window.viewport_size().width) / f32::from(window.rem_size()) * 16.0;
        (available - 32.0).clamp(1.0, 800.0) as u16
    } else {
        card_width(window)
    };
    let library = &this.artifacts;
    let view = cx.entity();
    let header = frame::header_bar()
        .child(frame::header_icon(t, AssetIcon::Files))
        .child(frame::title(t, s.title))
        .when_some(library.publication_selection(), |header, selection| {
            let opener = cx.entity();
            let (symbol, label) = if selection.item.is_some() && selection.session.is_some() {
                (AssetIcon::CloudUpload, s.publication.open)
            } else {
                (AssetIcon::Settings2, s.publication.go_settings)
            };
            header.child(
                Button::new("artifact-publication-open")
                    .small()
                    .ghost()
                    .icon(gpui_kit::component::Icon::new(symbol))
                    .accessibility_label(label)
                    .tooltip(label)
                    .on_click(move |_, window, cx| {
                        opener.update(cx, |this, cx| this.open_publication(&selection, window, cx))
                    }),
            )
        })
        .when(library.detail.is_some(), |header| {
            header.child(icon(
                t,
                "artifact-export",
                AssetIcon::Download,
                s.export,
                Action::Export,
                !library.busy(),
                cx,
            ))
        })
        .when(!library.rows.is_empty(), |header| {
            header.child(icon(
                t,
                "artifact-recycle",
                if library.trash {
                    AssetIcon::Undo2
                } else {
                    AssetIcon::Trash
                },
                if library.trash { s.restore } else { s.delete },
                Action::Recycle,
                !library.busy(),
                cx,
            ))
        })
        .child(
            frame::close_button(t, "artifacts-close", move |window, cx| {
                view.update(cx, |this, cx| this.hide(window, cx));
            })
            .role(gpui_kit::Role::Button)
            .aria_label(this.strings.panels.close)
            .tooltip({
                let label = this.strings.panels.close;
                move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx)
                }
            }),
        );
    let mut body = v_flex()
        .id("artifacts-main")
        .flex_1()
        .min_h_0()
        .track_focus(&this.focus_handle)
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            this.artifact_key(event, window, cx)
        }));
    if let Some(problem) = &library.problem {
        body = body.child(frame::notice_row(
            t,
            "artifacts-problem",
            frame::Tone::Failure,
            problem_text(strings, problem),
        ));
    }
    if let Some(detail) = &library.detail {
        if let Some(saved) = library.export_saved {
            body = body.child(frame::notice_row(
                t,
                "artifact-export-status",
                if saved {
                    frame::Tone::Note
                } else {
                    frame::Tone::Failure
                },
                if saved { s.exported } else { s.export_failed },
            ));
        }
        let nav = h_flex()
            .flex_none()
            .px(px_rems(frame::PAD_PX))
            .gap(px_rems(4))
            .child(icon(
                t,
                "artifacts-back",
                IconName::ArrowLeft,
                s.back,
                Action::Back,
                true,
                cx,
            ))
            .child(two_lines(
                t,
                detail.item.title.clone(),
                format_kind(&detail.item.kind).1.to_owned(),
            ));
        let mut versions = h_flex()
            .flex_none()
            .px(px_rems(frame::PAD_PX))
            .gap(px_rems(4))
            .when(detail.item.latest > 1, |row| {
                row.child(icon(
                    t,
                    "version-prev",
                    IconName::ChevronLeft,
                    s.prev_version,
                    Action::Previous,
                    detail.version > 1,
                    cx,
                ))
            })
            .child(frame::body(
                t,
                if detail.compare {
                    format!("v{} → v{}", detail.version - 1, detail.version)
                } else {
                    format!("v{}", detail.version)
                },
            ))
            .when(detail.item.latest > 1, |row| {
                row.child(icon(
                    t,
                    "version-next",
                    IconName::ChevronRight,
                    s.next_version,
                    Action::Next,
                    detail.version < detail.item.latest,
                    cx,
                ))
            })
            .when(detail.version > 1, |row| {
                row.child(icon(
                    t,
                    "artifacts-compare",
                    if detail.compare {
                        AssetIcon::FileText
                    } else {
                        AssetIcon::FileDiff
                    },
                    if detail.compare { s.source } else { s.compare },
                    Action::Compare,
                    !library.busy(),
                    cx,
                ))
            });
        if matches!(detail.item.kind.as_str(), "html" | "markdown" | "mermaid") {
            let view = cx.entity();
            let id = detail.item.id.clone();
            let ver = detail.version;
            let (label, symbol) = if library.diagram.shown() {
                (s.diagram_source, AssetIcon::FileCode)
            } else {
                (s.diagram_show, AssetIcon::Image)
            };
            let toggle = Button::new("artifact-diagram-toggle")
                .ghost()
                .small()
                .icon(gpui_kit::component::Icon::new(symbol))
                .accessibility_label(label)
                .tooltip(label)
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| {
                        if this
                            .artifacts
                            .detail
                            .as_ref()
                            .is_some_and(|d| d.item.id == id && d.version == ver)
                        {
                            window.focus(&this.focus_handle, cx);
                            this.artifact_action(Action::Diagram, cx);
                        }
                    })
                });
            versions = versions.child(toggle);
        }
        if let Some(page) = detail.page
            && (page.index > 0 || page.more)
        {
            let ready = matches!(library.diagram, Diagram::Ready(_));
            versions = versions
                .child(div().flex_1())
                .child(icon(
                    t,
                    "document-prev",
                    IconName::ChevronLeft,
                    s.prev_page,
                    Action::DocumentPage(false),
                    (ready || matches!(library.diagram, Diagram::Failed(_))) && page.index > 0,
                    cx,
                ))
                .child(frame::body(t, (u32::from(page.index) + 1).to_string()))
                .child(icon(
                    t,
                    "document-next",
                    IconName::ChevronRight,
                    s.next_page,
                    Action::DocumentPage(true),
                    ready && page.more,
                    cx,
                ));
        }
        body = body.child(nav).child(versions);
        if library.diagram.shown() {
            match &library.diagram {
                Diagram::Ready(ticket) => {
                    if let Some(picture) = this.diagram_image.element(
                        *ticket,
                        format!(
                            "{} · {} · v{}",
                            if detail.page.is_some() {
                                s.document
                            } else {
                                s.diagram
                            },
                            detail.item.title,
                            detail.version
                        ),
                        detail
                            .page
                            .map(|_| width.saturating_sub(2 * frame::PAD_PX + 2)),
                    ) {
                        body = if reading_document {
                            body.child(
                                frame::scroll_body("artifact-document")
                                    .track_scroll(&this.artifact_scroll)
                                    .px(px_rems(frame::PAD_PX))
                                    .child(picture),
                            )
                        } else {
                            body.child(picture)
                        };
                    }
                }
                Diagram::Failed(reason) => {
                    let message = match reason {
                        Some(Problem::Refused(Refusal::Unsupported)) => strings.unsupported,
                        Some(Problem::Refused(Refusal::Unavailable(_))) => s.diagram_unavailable,
                        Some(Problem::Failed(_)) => strings.failed,
                        _ => s.diagram_failed,
                    };
                    let view = cx.entity();
                    let retry = frame::styled_button(
                        t,
                        cx,
                        Button::new("artifact-diagram-retry"),
                        s.diagram_retry,
                        Some("R"),
                        ActionKind::Quiet,
                        frame::Stance::default(),
                    )
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| {
                            window.focus(&this.focus_handle, cx);
                            this.artifact_action(Action::RetryDiagram, cx);
                        })
                    });
                    body = body
                        .child(frame::notice_row(
                            t,
                            "artifact-diagram-error",
                            frame::Tone::Failure,
                            message,
                        ))
                        .child(h_flex().px(px_rems(frame::PAD_PX)).child(retry));
                }
                _ => body = body.child(frame::quiet(t, s.diagram_loading)),
            }
        } else {
            if detail.truncated {
                body = body.child(frame::notice_row(
                    t,
                    "artifacts-cut",
                    frame::Tone::Note,
                    s.truncated,
                ));
            }
            let panel = this.plugin_panel.as_ref().filter(|(key, _)| {
                !detail.compare && library.publication_selection().as_ref() == Some(key)
            });
            let content = if let Some((_, panel)) = panel {
                div().w_full().child(panel.clone())
            } else if library.busy() {
                frame::quiet(t, strings.loading)
            } else if detail.text.is_empty() && library.problem.is_none() {
                frame::quiet(
                    t,
                    if detail.compare {
                        s.no_changes
                    } else {
                        s.empty_text
                    },
                )
            } else {
                div()
                    .text_role(t.font.body)
                    .font_family(mono_font())
                    .text_color(t.text.primary)
                    .child(
                        gpui_kit::StyledText::new(detail.text.clone()).with_highlights(
                            detail.diff_marks.iter().map(|(range, kind)| {
                                use crate::diff::LineKind;
                                let color = match kind {
                                    LineKind::Added => t.diff.added_text,
                                    LineKind::Removed => t.diff.removed_text,
                                    LineKind::Context => t.text.secondary,
                                };
                                (
                                    range.clone(),
                                    gpui_kit::HighlightStyle {
                                        color: Some(color),
                                        ..Default::default()
                                    },
                                )
                            }),
                        ),
                    )
            };
            body = body.child(
                frame::scroll_body("artifact-source")
                    .track_scroll(&this.artifact_scroll)
                    .px(px_rems(frame::PAD_PX))
                    .py(px_rems(8))
                    .child(content),
            );
        }
    } else {
        let mut tabs = gpui_kit::base::Tabs::new("artifact-category-tabs")
            .flex()
            .items_center()
            .flex_none()
            .px(px_rems(frame::PAD_PX))
            .gap(px_rems(4));
        for (id, label, action, active) in [
            ("artifacts-library", s.live, Action::Library, !library.trash),
            ("artifacts-bin", s.bin, Action::Bin, library.trash),
        ] {
            let view = cx.entity();
            tabs = tabs.child(
                frame::keyboard_tab(t, id, label, active)
                    .key_context("ArtifactCategoryTab")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.artifact_action(action, cx));
                    }),
            );
        }
        let mut scope = h_flex()
            .flex_none()
            .px(px_rems(frame::PAD_PX))
            .py(px_rems(4))
            .child(div().flex_1().child(frame::quiet(
                t,
                if library.scoped() { s.session } else { s.all },
            )));
        if library.next.is_some() || library.previous_page().is_some() {
            scope = scope
                .child(icon(
                    t,
                    "artifact-page-prev",
                    IconName::ArrowLeft,
                    s.prev_page,
                    Action::Previous,
                    library.previous_page().is_some(),
                    cx,
                ))
                .child(icon(
                    t,
                    "artifact-page-next",
                    IconName::ArrowRight,
                    s.next_page,
                    Action::Next,
                    library.next.is_some(),
                    cx,
                ));
        }
        body = body.child(tabs).child(scope).child(rows(this, t, cx));
    }
    let multiple_pages = library
        .detail
        .as_ref()
        .and_then(|d| d.page)
        .is_some_and(|page| page.index != 0 || page.more);
    let keys = if reading_document && multiple_pages {
        s.document_keys
    } else if reading_document {
        s.document_single_keys
    } else if library.detail.is_some() {
        s.detail_keys
    } else if library.trash {
        s.bin_keys
    } else {
        s.list_keys
    };
    let (outer, card) = frame::frame(t, "knowledge-panel", s.title, width, focused, true);
    outer
        .child(card.child(header).child(body.child(frame::key_bar(
            t,
            keys,
            if library.trash { &["Enter"] } else { &[] },
        ))))
        .into_any_element()
}

fn rows(this: &KnowledgeView, t: &NavakTokens, cx: &mut Context<KnowledgeView>) -> AnyElement {
    let library = &this.artifacts;
    let strings = &this.strings.knowledge;
    if library.rows.is_empty() {
        if library.busy() {
            return frame::middle(t, IconName::LoaderCircle, strings.loading, "");
        }
        if library.problem.is_some() {
            return div().flex_1().into_any_element();
        }
        let s = &strings.artifacts;
        return frame::middle(
            t,
            IconName::Inbox,
            if library.trash { s.bin_empty } else { s.empty },
            "",
        );
    }
    let view = cx.entity();
    let tokens = *t;
    let list = uniform_list(
        "artifact-rows",
        library.rows.len(),
        move |range: Range<usize>, _, cx| {
            let state = &view.read(cx).artifacts;
            range
                .filter_map(|at| {
                    let item = state.rows.get(at)?;
                    let pick = view.clone();
                    let (symbol, format) = format_kind(&item.kind);
                    let version = format!("v{}", item.latest);
                    Some(
                        div().h(px_rems(ROW_PX)).pb(px_rems(2)).child(
                            frame::row_frame(&tokens, ("artifact-row", at), at == state.cursor)
                                .h_full()
                                .role(gpui_kit::Role::ListBoxOption)
                                .aria_selected(at == state.cursor)
                                .aria_label(format!("{} · {format} · {version}", item.title))
                                .child(crate::ui::icon(symbol, 16, tokens.text.secondary))
                                .child(
                                    frame::body(&tokens, item.title.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .truncate(),
                                )
                                .child(frame::quiet(&tokens, version).flex_none())
                                .on_click(move |_, window, cx| {
                                    pick.update(cx, |this, cx| {
                                        window.focus(&this.focus_handle, cx);
                                        this.artifact_action(Action::Open(at), cx);
                                    })
                                }),
                        ),
                    )
                })
                .collect()
        },
    )
    .track_scroll(&this.list_scroll)
    .flex_1()
    .min_h_0();
    v_flex()
        .id("artifact-listbox")
        .role(gpui_kit::Role::ListBox)
        .aria_label(strings.artifacts.title)
        .flex_1()
        .min_h_0()
        .child(list)
        .into_any_element()
}

fn format_kind(kind: &str) -> (AssetIcon, &str) {
    match kind {
        "html" => (AssetIcon::FileCode, "HTML"),
        "mermaid" => (AssetIcon::Workflow, "Mermaid"),
        "markdown" => (AssetIcon::FileText, "Markdown"),
        other => (AssetIcon::Files, other),
    }
}

/// A screenshot can exercise the same model and IPC as a palette-opened panel.
#[derive(Clone, Copy)]
pub(super) enum Shot {
    List,
    Source,
    Compare,
    Publication,
    Diagram,
    Document,
}

impl Shot {
    pub(super) fn requested() -> Option<Self> {
        if std::env::var("NAVAK_TEST_OFFSCREEN").as_deref() != Ok("1") {
            return None;
        }
        match std::env::var("NAVAK_SHOT_ARTIFACTS").as_deref() {
            Ok("list") => Some(Self::List),
            Ok("source") => Some(Self::Source),
            Ok("compare") => Some(Self::Compare),
            Ok("publication") => Some(Self::Publication),
            Ok("diagram") => Some(Self::Diagram),
            Ok("document") => Some(Self::Document),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Source => "source",
            Self::Compare => "compare",
            Self::Publication => "publication",
            Self::Diagram => "diagram",
            Self::Document => "document",
        }
    }

    fn verify(self, library: &super::super::artifacts::Library) -> Result<(), &'static str> {
        if library.busy() || library.problem.is_some() {
            return Err("library did not finish loading");
        }
        if matches!(self, Self::Document) {
            return if !library.trash
                && library.detail.as_ref().is_some_and(|d| {
                    d.item.title == "Заметки к выпуску"
                        && d.item.kind == "markdown"
                        && d.version == 1
                        && d.page.is_some_and(|p| p.index == 0)
                        && matches!(library.diagram, Diagram::Ready(_))
                }) {
                Ok(())
            } else {
                Err("the installed fixture document was not displayed")
            };
        }
        if library.trash
            || !library
                .rows
                .iter()
                .map(|item| item.id.as_str())
                .eq(["release", "metrics"])
        {
            return Err("expected both fixture documents in the library");
        }
        if matches!(self, Self::List) {
            return if library.detail.is_none() {
                Ok(())
            } else {
                Err("list was replaced by a preview")
            };
        }
        let Some(detail) = &library.detail else {
            return Err("no preview was returned");
        };
        if matches!(self, Self::Diagram) {
            return if detail.item.id == "metrics"
                && detail.item.kind == "mermaid"
                && detail.version == 2
                && matches!(library.diagram, Diagram::Ready(_))
            {
                Ok(())
            } else {
                Err("expected the fixture diagram for version two")
            };
        }
        if detail.item.id != "release" || detail.version != 3 || detail.truncated {
            return Err("wrong document, version or incomplete preview");
        }
        match self {
            Self::Source | Self::Publication
                if !detail.compare && detail.text.starts_with("# ") =>
            {
                Ok(())
            }
            Self::Compare if detail.compare && detail.text.starts_with("--- v2\n+++ v3\n@@") => {
                Ok(())
            }
            _ => Err("expected fixture source or comparison was not rendered"),
        }
    }

    fn verify_view(self, panel: &KnowledgeView) -> Result<(), &'static str> {
        self.verify(&panel.artifacts)?;
        if matches!(self, Self::Diagram | Self::Document)
            && !matches!(panel.artifacts.diagram,Diagram::Ready(id) if panel.diagram_image.has(id))
        {
            return Err("preview image was not drawn");
        }
        if matches!(self, Self::Publication)
            && !panel.publication.sheet.as_ref().is_some_and(|s| {
                !s.busy()
                    && s.status.is_some()
                    && !s.held
                    && panel.artifacts.publication_selection().as_ref() == Some(&s.selection)
            })
        {
            return Err("publication status for the selected version was not displayed");
        }
        Ok(())
    }
}

impl KnowledgeView {
    pub(crate) fn artifact_connected(
        &mut self,
        session: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.artifact_shot.is_some() && self.screen != Some(Screen::Artifacts) {
            self.show(Screen::Artifacts, session, None, window, cx);
        } else if self.screen == Some(Screen::Artifacts) && !self.artifacts.busy() {
            self.plugin_panel = None;
            self.dismiss_publication();
            let ask = self.artifacts.page(0);
            self.emit_all([ask], cx);
            cx.notify();
        }
    }

    pub(super) fn advance_artifact_shot(&mut self, asks: &mut Vec<PanelRequest>) {
        if self.artifacts.busy() || self.artifacts.problem.is_some() {
            return;
        }
        let Some(shot) = self.artifact_shot else {
            return;
        };
        if self.artifacts.detail.is_some() {
            if matches!(shot, Shot::Publication)
                && self.publication.sheet.is_none()
                && let Some(selection) = self.artifacts.publication_selection()
            {
                asks.push(self.publication.open(selection));
            }
            return;
        }
        if matches!(shot, Shot::Document) {
            asks.extend(self.artifacts.open_item(0));
        } else if !matches!(shot, Shot::List)
            && let Some(ask) = self
                .artifacts
                .select(usize::from(matches!(shot, Shot::Diagram)))
        {
            if matches!(shot, Shot::Diagram) {
                asks.push(self.artifacts.toggle_diagram().unwrap_or(ask));
            } else if matches!(shot, Shot::Compare) {
                // Request the comparison directly instead of dispatching a superseded preview.
                asks.push(self.artifacts.compare().unwrap_or(ask));
            } else {
                asks.push(ask);
            }
        }
    }

    // Called by the artifact panel's render. The next-frame callback runs after this
    // frame has been drawn and presented, and rechecks that it is still the same view.
    pub(super) fn signal_artifact_frame(&mut self, window: &Window, cx: &Context<Self>) {
        if self.artifacts.busy() || self.publication.sheet.as_ref().is_some_and(|s| s.busy()) {
            return;
        }
        let Some(shot) = self.artifact_shot.take() else {
            return;
        };
        let drawn = shot.verify_view(self);
        let view = cx.entity();
        window.on_next_frame(move |_, cx| {
            let panel = view.read(cx);
            let result = drawn.and_then(|()| {
                if panel.screen == Some(Screen::Artifacts) {
                    shot.verify_view(panel)
                } else {
                    Err("artifact panel closed before capture")
                }
            });
            match result {
                Ok(()) => println!("ARTIFACTS {} ready", shot.name()),
                Err(why) => println!("ARTIFACTS {} failed: {why}", shot.name()),
            }
        });
    }
}

#[cfg(test)]
mod shot_tests {
    use super::super::super::artifacts::{Detail, Library};
    use super::Shot;
    use navak_ipc::ArtifactRow;

    #[test]
    fn a_capture_requires_the_requested_fixture_view_and_its_loaded_content() {
        let mut library = Library::default();
        assert!(Shot::List.verify(&library).is_err());
        library.rows = ["release", "metrics"]
            .into_iter()
            .map(|id| ArtifactRow {
                id: id.to_owned(),
                title: id.to_owned(),
                kind: "markdown".to_owned(),
                latest: 3,
            })
            .collect();
        assert!(Shot::List.verify(&library).is_ok());
        library.detail = Some(Detail {
            item: library.rows[0].clone(),
            version: 3,
            compare: false,
            text: gpui_kit::SharedString::default(),
            diff_marks: Vec::new(),
            truncated: false,
            page: None,
        });
        assert!(Shot::List.verify(&library).is_err());
        assert!(Shot::Source.verify(&library).is_err());
        library.detail.as_mut().unwrap().text = "# Sample".into();
        assert!(Shot::Source.verify(&library).is_ok());
        assert!(Shot::Compare.verify(&library).is_err());
        let detail = library.detail.as_mut().unwrap();
        detail.compare = true;
        detail.text = "--- v2\n+++ v3\n@@ -1 +1 @@".into();
        assert!(Shot::Compare.verify(&library).is_ok());
    }
}
