//! "Import from Claude Code" in the MCP panel: one button, the list of what
//! would be imported (a dry run), and the import once the owner confirms it.
//!
//! The model asks nothing by itself; the view draws [`render`] and passes
//! the presses. The list holds names only: the engine never sends a value.

use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use navak_ipc::{McpImportAction, McpImportSummary};

use super::McpPanel;
use super::edit::McpRefusal;
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};
use crate::panel_frame as look;
use crate::side_panel::view::SidePanelView;
use crate::theme::{NavakTokens, px_rems};

/// Where the import stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ClaudeImport {
    /// Nothing shown.
    #[default]
    Idle,
    /// The list is being read.
    Listing(RequestId),
    /// The list, waiting for the owner.
    Listed(Box<McpImportSummary>),
    /// The confirmed import runs; the list stays in view.
    Importing(RequestId, Box<McpImportSummary>),
    /// The import went through.
    Done(Box<McpImportSummary>),
    /// The engine refused or failed.
    Failed(ImportFailure),
}

/// Why the import was not done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportFailure {
    /// The engine is older than the import (1.43).
    Unsupported,
    /// The engine refused, in its words.
    Refused(String),
    /// No answer, or another failure.
    Failed(ActionError),
}

impl McpPanel {
    /// Where the import from Claude Code stands.
    pub fn claude_import(&self) -> &ClaudeImport {
        &self.claude_import
    }

    /// Whether the focused MCP panel can offer a new preview.
    pub(crate) fn can_open_import(&self) -> bool {
        self.visible()
            && self.list_state() == super::ListState::Ready
            && self.config().is_some()
            && !self.edit_unsupported()
            && self.form().is_none()
            && self.confirming().is_none()
            && self.removing().is_none()
            && matches!(self.claude_import, ClaudeImport::Idle)
    }

    /// The button: reads the list of what would be imported.
    pub fn import_list(&mut self) -> Option<PanelRequest> {
        if matches!(
            self.claude_import,
            ClaudeImport::Listing(_) | ClaudeImport::Importing(..)
        ) {
            return None;
        }
        let request = self.request(PanelOp::McpImportClaude {
            preview_token: None,
        });
        self.claude_import = ClaudeImport::Listing(request.request);
        Some(request)
    }

    /// The owner confirmed the list: imports.
    pub fn import_confirm(&mut self) -> Option<PanelRequest> {
        let ClaudeImport::Listed(list) = &self.claude_import else {
            return None;
        };
        if list.added.is_empty() && list.profiles.is_empty() {
            return None;
        }
        let preview_token = list.preview_token.clone()?;
        let list = list.clone();
        let request = self.request(PanelOp::McpImportClaude {
            preview_token: Some(preview_token),
        });
        self.claude_import = ClaudeImport::Importing(request.request, list);
        Some(request)
    }

    /// Closes the list or the result. An import under way keeps running and
    /// its answer is still taken.
    pub fn import_close(&mut self) {
        if !matches!(self.claude_import, ClaudeImport::Importing(..)) {
            self.claude_import = ClaudeImport::Idle;
        }
    }

    /// An answer to one of the import's requests, or `None` when it is not
    /// one. After an import the servers, the profiles and the file are read
    /// again: the engine applied them already.
    pub(super) fn on_import_answer(
        &mut self,
        request: RequestId,
        outcome: &Result<PanelReply, ActionError>,
    ) -> Option<Vec<PanelRequest>> {
        let importing = match &self.claude_import {
            ClaudeImport::Listing(id) if *id == request => false,
            ClaudeImport::Importing(id, _) if *id == request => true,
            _ => return None,
        };
        self.claude_import = match outcome {
            Ok(PanelReply::McpImported(summary)) if importing => {
                ClaudeImport::Done(summary.clone())
            }
            Ok(PanelReply::McpImported(summary))
                if summary.dry_run
                    && summary
                        .preview_token
                        .as_deref()
                        .is_some_and(|token| !token.is_empty()) =>
            {
                ClaudeImport::Listed(summary.clone())
            }
            Ok(PanelReply::McpImported(_)) => ClaudeImport::Failed(ImportFailure::Unsupported),
            Ok(PanelReply::McpEditRefused { refusal, message }) => {
                ClaudeImport::Failed(match refusal {
                    McpRefusal::Unsupported => ImportFailure::Unsupported,
                    McpRefusal::Failed(error) => ImportFailure::Failed(*error),
                    _ => ImportFailure::Refused(message.clone()),
                })
            }
            Ok(_) => ClaudeImport::Failed(ImportFailure::Failed(ActionError::Unknown)),
            Err(error) => ClaudeImport::Failed(ImportFailure::Failed(*error)),
        };
        let mut asks = Vec::new();
        if importing {
            asks.extend(self.read_status());
            asks.extend(self.read_profiles());
            asks.extend(self.read_config());
        }
        Some(asks)
    }
}

/// Strings of the import, in both languages.
#[derive(Debug)]
pub struct ImportStrings {
    /// The button.
    pub button: &'static str,
    /// While the list is read.
    pub listing: &'static str,
    /// Heading of the list.
    pub title: &'static str,
    /// A server line: `{name}`, `{type}`, `{profiles}`.
    pub line: &'static str,
    /// Added under another name: `{name}`.
    pub renamed: &'static str,
    /// Already in Navak.
    pub present: &'static str,
    /// Secrets of a server, to the credential store: `{names}`.
    pub secrets: &'static str,
    /// Heading of what is left out: `{n}`.
    pub skipped: &'static str,
    /// Profiles created or extended: `{names}`.
    pub profiles: &'static str,
    /// How a project's profile is used.
    pub profile_hint: &'static str,
    /// Nothing new to import.
    pub nothing: &'static str,
    /// The confirm button: `{n}` servers.
    pub confirm: &'static str,
    /// Only profile membership changes.
    pub update_profiles: &'static str,
    /// While importing.
    pub importing: &'static str,
    /// After: `{n}` servers, `{s}` secrets.
    pub done: &'static str,
    /// Closes the list.
    pub close: &'static str,
    /// The engine is older than the import.
    pub unsupported: &'static str,
    /// Not done: `{message}`.
    pub failed: &'static str,
}

/// English.
pub const IMPORT_EN: ImportStrings = ImportStrings {
    button: "Import from Claude Code",
    listing: "Reading Claude Code's settings…",
    title: "MCP servers of Claude Code",
    line: "{name} · {type} → {profiles}",
    renamed: "as {name}",
    present: "already in Navak",
    secrets: "secrets to Windows Credential Manager: {names}",
    skipped: "Not imported ({n})",
    profiles: "Profiles: {names}",
    profile_hint: "A project's servers are in its claude-… profile: choose it for a session in the profile list below.",
    nothing: "Nothing new: every server that can work is in Navak already.",
    confirm: "Import {n}",
    update_profiles: "Update profiles",
    importing: "Importing…",
    done: "Imported {n} servers, {s} secrets. Sessions get them from their next turn.",
    close: "Close",
    unsupported: "This engine cannot import from Claude Code; update it.",
    failed: "Not done: {message}",
};

/// Russian.
pub const IMPORT_RU: ImportStrings = ImportStrings {
    button: "Импортировать из Claude Code",
    listing: "Читаю настройки Claude Code…",
    title: "Серверы MCP из Claude Code",
    line: "{name} · {type} → {profiles}",
    renamed: "под именем {name}",
    present: "уже есть в Navak",
    secrets: "секреты в диспетчер учётных данных Windows: {names}",
    skipped: "Не импортируются ({n})",
    profiles: "Профили: {names}",
    profile_hint: "Серверы проекта — в его профиле claude-…: выберите его для сессии в списке профилей ниже.",
    nothing: "Нового нет: все серверы, которые могут работать, уже в Navak.",
    confirm: "Импортировать {n}",
    update_profiles: "Обновить профили",
    importing: "Импортирую…",
    done: "Импортировано серверов: {n}, секретов: {s}. Сессии получат их со следующего хода.",
    close: "Закрыть",
    unsupported: "Этот движок не умеет импортировать из Claude Code, обновите его.",
    failed: "Не сделано: {message}",
};

/// One server's line of the list.
pub fn server_line(s: &ImportStrings, server: &navak_ipc::McpImportedServer) -> String {
    let profiles = if server.profiles.is_empty() {
        "-".to_owned()
    } else {
        server.profiles.join(", ")
    };
    let mut line = s
        .line
        .replace("{name}", &server.source_name)
        .replace("{type}", &server.transport)
        .replace("{profiles}", &profiles);
    match server.action {
        McpImportAction::Added => {}
        McpImportAction::Renamed => {
            line.push_str(", ");
            line.push_str(&s.renamed.replace("{name}", server.name.as_str()));
        }
        McpImportAction::Present => {
            line.push_str(", ");
            line.push_str(s.present);
        }
    }
    line
}

fn small(t: &NavakTokens, text: String, muted: bool) -> gpui_kit::Div {
    let ink = look::ink(t);
    div()
        .text_size(px_rems(12))
        .line_height(px_rems(18))
        .text_color(if muted { ink.muted } else { ink.text2 })
        .child(SharedString::from(text))
}

impl SidePanelView {
    /// The button and I both open the same dry run. The button goes away
    /// while it loads, so keyboard focus belongs to the panel itself.
    pub(crate) fn open_mcp_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mcp.can_open_import()
            && let Some(ask) = self.mcp.import_list()
        {
            window.focus(&self.focus_handle, cx);
            cx.emit(crate::side_panel::view::PanelCommand(ask));
            cx.notify();
        }
    }

    /// Restores panel navigation for both the close button and Escape.
    pub(crate) fn close_mcp_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.import_close();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }
}

/// The list, the progress or the result; `None` while idle.
pub(super) fn render(
    this: &SidePanelView,
    t: &NavakTokens,
    cx: &mut Context<SidePanelView>,
) -> Option<AnyElement> {
    let s = this.strings.panels.edit.import;
    let ink = look::ink(t);
    let state = this.mcp.claude_import();
    let close = |cx: &mut Context<SidePanelView>| {
        let view = cx.entity();
        Button::new("mcp-import-close")
            .small()
            .ghost()
            .label(s.close)
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.close_mcp_import(window, cx));
            })
    };
    let frame = v_flex()
        .id("mcp-import")
        .flex_1()
        .min_h_0()
        .gap(px_rems(6))
        .p(px_rems(10));
    let element = match state {
        ClaudeImport::Idle => return None,
        ClaudeImport::Listing(_) => frame.child(look::quiet(t, s.listing)),
        ClaudeImport::Failed(failure) => frame
            .child(look::notice(
                t,
                look::Tone::Failure,
                match failure {
                    ImportFailure::Unsupported => s.unsupported.to_owned(),
                    ImportFailure::Refused(message) => s.failed.replace("{message}", message),
                    ImportFailure::Failed(error) => s.failed.replace(
                        "{message}",
                        crate::side_panel::view::reason(&this.strings.panels, *error),
                    ),
                },
            ))
            .child(h_flex().justify_end().child(close(cx))),
        ClaudeImport::Done(summary) => frame
            .child(look::notice(
                t,
                look::Tone::Note,
                s.done
                    .replace("{n}", &summary.added.len().to_string())
                    .replace("{s}", &summary.secrets.len().to_string()),
            ))
            .children(
                (!summary.profiles.is_empty()).then(|| small(t, s.profile_hint.to_owned(), true)),
            )
            .child(h_flex().justify_end().child(close(cx))),
        ClaudeImport::Listed(summary) | ClaudeImport::Importing(_, summary) => {
            let busy = matches!(state, ClaudeImport::Importing(..));
            let frame = frame.child(
                div()
                    .text_size(px_rems(13))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(ink.text)
                    .child(s.title),
            );
            let mut list = v_flex()
                .id("mcp-import-list")
                .flex_1()
                .min_h_0()
                .gap(px_rems(5))
                .overflow_y_scroll();
            for server in &summary.servers {
                let present = server.action == McpImportAction::Present;
                list = list.child(small(t, server_line(s, server), present));
                if !present && !server.secrets.is_empty() {
                    list = list.child(
                        small(
                            t,
                            s.secrets.replace("{names}", &server.secrets.join(", ")),
                            true,
                        )
                        .pl(px_rems(12)),
                    );
                }
            }
            if !summary.profiles.is_empty() {
                list = list.child(small(
                    t,
                    s.profiles.replace("{names}", &summary.profiles.join(", ")),
                    false,
                ));
            }
            if !summary.not_imported.is_empty() {
                list = list.child(
                    div()
                        .pt(px_rems(4))
                        .text_size(px_rems(12))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(ink.text2)
                        .child(
                            s.skipped
                                .replace("{n}", &summary.not_imported.len().to_string()),
                        ),
                );
                for skipped in &summary.not_imported {
                    list = list.child(small(
                        t,
                        format!("{}: {}", skipped.name, skipped.reason),
                        true,
                    ));
                }
            }
            let nothing = summary.added.is_empty() && summary.profiles.is_empty();
            for warning in &summary.warnings {
                list = list.child(look::notice(t, look::Tone::Attention, warning.clone()));
            }
            if nothing {
                list = list.child(look::notice(t, look::Tone::Note, s.nothing));
            }
            let mut buttons = h_flex().gap(px_rems(8)).justify_end();
            if busy {
                buttons = buttons.child(look::quiet(t, s.importing));
            } else {
                buttons = buttons.child(close(cx));
                if !nothing {
                    let view = cx.entity();
                    buttons = buttons.child(
                        Button::new("mcp-import-confirm")
                            .small()
                            .primary()
                            .label(if summary.added.is_empty() {
                                s.update_profiles.to_owned()
                            } else {
                                s.confirm.replace("{n}", &summary.added.len().to_string())
                            })
                            .on_click(move |_, window, cx| {
                                view.update(cx, |this, cx| {
                                    let ask = this.mcp.import_confirm();
                                    if let Some(ask) = ask {
                                        window.focus(&this.focus_handle, cx);
                                        cx.emit(crate::side_panel::view::PanelCommand(ask));
                                    }
                                    cx.notify();
                                });
                            }),
                    );
                }
            }
            frame.child(list).child(buttons.flex_none())
        }
    };
    Some(element.into_any_element())
}

/// The button that reads the list.
pub(super) fn button(
    this: &SidePanelView,
    show_label: bool,
    cx: &mut Context<SidePanelView>,
) -> Button {
    let s = this.strings.panels.edit.import;
    let view = cx.entity();
    Button::new("mcp-import-claude")
        .small()
        .ghost()
        .icon(gpui_kit::assets::IconName::Import)
        .accessibility_label(s.button)
        .tooltip(format!("{} · I", s.button))
        .when(show_label, |button| button.label(s.button))
        .on_click(move |_, window, cx| {
            view.update(cx, |this, cx| this.open_mcp_import(window, cx));
        })
}
