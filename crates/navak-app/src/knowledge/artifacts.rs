//! State of the artifact panel. A reply updates only the request that is still on screen.

use gpui_kit::SharedString;
use navak_core::model::SessionId;
use navak_ipc::{ArtifactDiagramFormat, ArtifactPageTheme};
use navak_ipc::{ArtifactLibraryReply as Reply, ArtifactLibraryRequest as Request, ArtifactRow};

use super::{ARTIFACT_REQUESTS, Ids, Problem, step};
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

#[derive(Clone, Debug)]
pub(super) struct Library {
    ids: Ids,
    session: Option<SessionId>,
    open: bool,
    pub(super) trash: bool,
    offset: u32,
    pub(super) next: Option<u32>,
    pub(super) rows: Vec<ArtifactRow>,
    pub(super) cursor: usize,
    pub(super) detail: Option<Detail>,
    pub(super) diagram: Diagram,
    pub(super) problem: Option<Problem>,
    pending: Option<RequestId>,
    rendering: Option<RequestId>,
    page_theme: Option<ArtifactPageTheme>,
    next_render: Option<PanelRequest>,
    initial_preview: Option<RequestId>,
    mutation: Option<RequestId>,
    export_request: Option<(RequestId, Option<ArtifactDiagramFormat>)>,
    pub(super) export: Option<Export>,
    pub(super) export_saved: Option<bool>,
}

#[derive(Clone, Default)]
pub(super) enum Diagram {
    #[default]
    Source,
    Requested(RequestId),
    Bytes(RequestId, String),
    Decoding(RequestId),
    Ready(RequestId),
    Suspended,
    Failed(Option<Problem>),
}

impl std::fmt::Debug for Diagram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Diagram")
            .field(&std::mem::discriminant(self))
            .finish()
    }
}

impl Diagram {
    pub(super) fn shown(&self) -> bool {
        !matches!(self, Self::Source)
    }
    pub(super) fn busy(&self) -> bool {
        matches!(
            self,
            Self::Requested(_) | Self::Bytes(..) | Self::Decoding(_)
        )
    }
}

#[derive(Clone)]
pub(super) struct Export {
    pub(super) id: String,
    pub(super) version: u32,
    pub(super) suggested_name: String,
    pub(super) format: Option<ArtifactDiagramFormat>,
    pub(super) encoded: String,
}

impl std::fmt::Debug for Export {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Export")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub(super) struct Detail {
    pub(super) item: ArtifactRow,
    pub(super) version: u32,
    pub(super) compare: bool,
    pub(super) text: SharedString,
    pub(super) diff_marks: Vec<(std::ops::Range<usize>, crate::diff::LineKind)>,
    pub(super) truncated: bool,
    pub(super) page: Option<DocumentPage>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DocumentPage {
    pub(super) index: u16,
    pub(super) more: bool,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            ids: Ids::new(ARTIFACT_REQUESTS),
            session: None,
            open: false,
            trash: false,
            offset: 0,
            next: None,
            rows: Vec::new(),
            cursor: 0,
            detail: None,
            diagram: Diagram::Source,
            problem: None,
            pending: None,
            rendering: None,
            page_theme: None,
            next_render: None,
            initial_preview: None,
            mutation: None,
            export_request: None,
            export: None,
            export_saved: None,
        }
    }
}

impl Library {
    // The engine has one native renderer. While it is finishing an old selection, remember
    // only the latest preview or export that the window still wants.
    pub(super) fn admit(&mut self, ask: PanelRequest) -> Option<PanelRequest> {
        if !matches!(
            ask.op,
            PanelOp::Artifacts(Request::ExportDiagram { .. } | Request::RenderPage { .. })
        ) {
            return Some(ask);
        }
        if self.rendering.is_some() {
            self.next_render = Some(ask);
            return None;
        }
        self.rendering = Some(ask.request);
        Some(ask)
    }

    fn ask(&mut self, action: Request) -> PanelRequest {
        self.problem = None;
        self.export_request = None;
        self.export_saved = None;
        let request = self.ids.next();
        self.pending = Some(request);
        PanelRequest {
            request,
            op: PanelOp::Artifacts(action),
        }
    }

    pub(super) fn open(&mut self, session: Option<SessionId>) -> Vec<PanelRequest> {
        self.open = true;
        self.session = session;
        self.trash = false;
        vec![self.page(0)]
    }

    pub(super) fn busy(&self) -> bool {
        self.pending.is_some() || self.mutation.is_some() || self.diagram.busy()
    }

    pub(super) fn publication_selection(&self) -> Option<super::publication::Selection> {
        (self.open && !self.trash && !self.busy() && self.problem.is_none()).then(|| {
            super::publication::Selection {
                session: self.session.clone(),
                item: self.detail.as_ref().map(|d| (d.item.id.clone(), d.version)),
            }
        })
    }

    pub(super) fn scoped(&self) -> bool {
        self.session.is_some()
    }

    pub(super) fn close(&mut self) {
        self.diagram = Diagram::Source;
        self.open = false;
        self.pending = None;
        self.export_request = None;
        self.export = None;
    }

    pub(super) fn follow(&mut self, session: Option<SessionId>) -> Option<PanelRequest> {
        if !self.open || self.session == session {
            return None;
        }
        self.session = session;
        Some(self.page(0))
    }

    pub(super) fn page(&mut self, offset: u32) -> PanelRequest {
        self.diagram = Diagram::Source;
        self.offset = offset;
        self.cursor = 0;
        self.detail = None;
        self.next = None;
        self.rows.clear();
        self.ask(Request::List {
            session_id: self.session.clone(),
            trash: self.trash,
            offset,
        })
    }

    pub(super) fn toggle_trash(&mut self) -> PanelRequest {
        self.trash = !self.trash;
        self.page(0)
    }

    pub(super) fn previous_page(&self) -> Option<u32> {
        (self.offset > 0).then(|| self.offset.saturating_sub(navak_ipc::ARTIFACTS_PER_PAGE))
    }

    pub(super) fn move_by(&mut self, by: isize) {
        if self.detail.is_none() {
            self.cursor = step(self.cursor, by, self.rows.len());
        }
    }

    /// Open in reading mode. Source remains available on installations without the renderer.
    pub(super) fn open_item(&mut self, index: usize) -> Option<PanelRequest> {
        let source = self.select(index)?;
        if let Some(image) = self.toggle_diagram() {
            self.initial_preview = Some(image.request);
            Some(image)
        } else {
            Some(source)
        }
    }

    pub(super) fn select(&mut self, index: usize) -> Option<PanelRequest> {
        if self.mutation.is_some() {
            return None;
        }
        let item = self.rows.get(index)?.clone();
        self.cursor = index;
        if self.trash {
            return None;
        }
        let version = item.latest;
        self.detail = Some(Detail {
            item,
            version,
            compare: false,
            text: SharedString::default(),
            diff_marks: Vec::new(),
            truncated: false,
            page: None,
        });
        self.preview(version, false)
    }

    pub(super) fn preview(&mut self, version: u32, compare: bool) -> Option<PanelRequest> {
        if self.mutation.is_some() {
            return None;
        }
        let detail = self.detail.as_mut()?;
        if version == 0 || version > detail.item.latest || compare && version < 2 {
            return None;
        }
        detail.version = version;
        detail.page = None;
        self.diagram = Diagram::Source;
        detail.compare = compare;
        detail.text = SharedString::default();
        detail.diff_marks.clear();
        detail.truncated = false;
        let id = detail.item.id.clone();
        Some(self.ask(if compare {
            Request::Compare {
                id,
                from: version - 1,
                to: version,
            }
        } else {
            Request::Read {
                id,
                version: Some(version),
            }
        }))
    }

    pub(super) fn recycle(&mut self) -> Option<PanelRequest> {
        if !self.open || self.busy() {
            return None;
        }
        let id = self.rows.get(self.cursor)?.id.clone();
        let ask = self.ask(if self.trash {
            Request::Restore { id }
        } else {
            Request::Trash { id }
        });
        self.mutation = Some(ask.request);
        Some(ask)
    }

    pub(super) fn adjacent(&mut self, forward: bool) -> Option<PanelRequest> {
        if let Some(detail) = &self.detail {
            let version = if forward {
                detail.version.checked_add(1)?
            } else {
                detail.version.checked_sub(1)?
            };
            return if self.diagram.shown() {
                self.request_image(version, 0)
            } else {
                self.preview(version, detail.compare && version >= 2)
            };
        }
        let offset = if forward {
            self.next
        } else {
            self.previous_page()
        }?;
        Some(self.page(offset))
    }

    pub(super) fn compare(&mut self) -> Option<PanelRequest> {
        let detail = self.detail.as_ref()?;
        self.preview(detail.version, !detail.compare)
    }

    pub(super) fn toggle_diagram(&mut self) -> Option<PanelRequest> {
        let detail = self.detail.as_ref()?;
        let version = detail.version;
        if self.diagram.shown() {
            self.preview(version, false)
        } else {
            self.request_image(version, 0)
        }
    }

    pub(super) fn retry_diagram(&mut self) -> Option<PanelRequest> {
        if !matches!(self.diagram, Diagram::Failed(_)) {
            return None;
        }
        self.refresh_image()
    }

    pub(super) fn refresh_image(&mut self) -> Option<PanelRequest> {
        let detail = self.detail.as_ref()?;
        self.request_image(detail.version, detail.page.map_or(0, |p| p.index))
    }

    pub(super) fn set_page_theme(&mut self, theme: ArtifactPageTheme) -> Option<PanelRequest> {
        if self.page_theme == Some(theme) || self.export_request.is_some() {
            return None;
        }
        self.page_theme = Some(theme);
        let detail = self.detail.as_ref()?;
        let index = detail.page?.index;
        if matches!(self.diagram, Diagram::Source | Diagram::Suspended) {
            return None;
        }
        let opening =
            matches!(self.diagram, Diagram::Requested(id) if self.initial_preview == Some(id));
        let request = self.repaint_page(detail.version, index)?;
        if opening {
            self.initial_preview = Some(request.request);
        }
        Some(request)
    }

    fn repaint_page(&mut self, version: u32, index: u16) -> Option<PanelRequest> {
        let problem = self.problem.take();
        let saved = self.export_saved;
        let request = self.request_image(version, index);
        self.problem = problem;
        self.export_saved = saved;
        request
    }

    pub(super) fn turn_page(&mut self, forward: bool) -> Option<PanelRequest> {
        let detail = self.detail.as_ref()?;
        let page = detail.page?;
        if !matches!(self.diagram, Diagram::Ready(_))
            && (forward || !matches!(self.diagram, Diagram::Failed(_)))
        {
            return None;
        }
        let index = if forward && page.more {
            page.index.checked_add(1)?
        } else if !forward {
            page.index.checked_sub(1)?
        } else {
            return None;
        };
        self.request_image(detail.version, index)
    }

    fn request_image(&mut self, version: u32, index: u16) -> Option<PanelRequest> {
        let detail = self.detail.as_mut()?;
        if !self.open
            || self.trash
            || self.mutation.is_some()
            || !(1..=detail.item.latest).contains(&version)
        {
            return None;
        }
        let id = detail.item.id.clone();
        let operation = match detail.item.kind.as_str() {
            "mermaid" if index == 0 => Request::ExportDiagram {
                id,
                version,
                format: ArtifactDiagramFormat::Png,
            },
            "html" | "markdown" => Request::RenderPage {
                id,
                version,
                index,
                theme: self.page_theme,
            },
            _ => return None,
        };
        detail.page = matches!(operation, Request::RenderPage { .. })
            .then_some(DocumentPage { index, more: false });
        detail.version = version;
        detail.compare = false;
        detail.text = SharedString::default();
        detail.diff_marks.clear();
        detail.truncated = false;
        self.pending = None;
        self.problem = None;
        self.export_request = None;
        self.export_saved = None;
        let request = self.ids.next();
        self.diagram = Diagram::Requested(request);
        Some(PanelRequest {
            request,
            op: PanelOp::Artifacts(operation),
        })
    }

    pub(super) fn take_diagram_bytes(&mut self) -> Option<(RequestId, String)> {
        if let Diagram::Bytes(ticket, _) = self.diagram
            && let Diagram::Bytes(_, bytes) =
                std::mem::replace(&mut self.diagram, Diagram::Decoding(ticket))
        {
            return Some((ticket, bytes));
        }
        None
    }

    pub(super) fn diagram_decoded(&mut self, ticket: RequestId, ok: bool) -> bool {
        if !matches!(self.diagram,Diagram::Decoding(wanted) if wanted==ticket) {
            return false;
        }
        self.diagram = if ok {
            Diagram::Ready(ticket)
        } else {
            Diagram::Failed(None)
        };
        true
    }

    pub(super) fn export_source(&mut self) -> Option<PanelRequest> {
        self.export_file(None)
    }

    pub(super) fn export_file(
        &mut self,
        format: Option<ArtifactDiagramFormat>,
    ) -> Option<PanelRequest> {
        if !self.open || self.busy() {
            return None;
        }
        let detail = self.detail.as_ref()?;
        let id = detail.item.id.clone();
        let version = detail.version;
        let action = match format {
            Some(format) if detail.item.kind == "mermaid" => Request::ExportDiagram {
                id,
                version,
                format,
            },
            Some(_) => return None,
            None => Request::ExportSource { id, version },
        };
        let ask = self.ask(action);
        self.export_request = Some((ask.request, format));
        Some(ask)
    }

    pub(super) fn back(&mut self) -> bool {
        self.diagram = Diagram::Source;
        if self.detail.take().is_none() {
            return false;
        }
        self.pending = None;
        self.problem = None;
        true
    }

    pub(super) fn answer(
        &mut self,
        request: RequestId,
        reply: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        if self.rendering == Some(request) {
            self.rendering = None;
            if let Some(next) = self.next_render.take()
                && self.open
                && (matches!(self.diagram, Diagram::Requested(id) if id == next.request)
                    || (self.pending == Some(next.request)
                        && self
                            .export_request
                            .is_some_and(|(id, _)| id == next.request)))
            {
                return vec![next];
            }
        }
        if matches!(self.diagram,Diagram::Requested(wanted) if wanted==request) {
            if matches!(
                reply,
                Ok(PanelReply::KnowledgeRefused(super::Refusal::Changed))
            ) && let Some(detail) = &self.detail
                && detail.page.is_some_and(|page| page.index > 0)
            {
                // A color-scheme media query can shorten an HTML document.
                return self.repaint_page(detail.version, 0).into_iter().collect();
            }
            if self.initial_preview.take() == Some(request)
                && matches!(
                    reply,
                    Ok(PanelReply::KnowledgeRefused(
                        super::Refusal::Unsupported | super::Refusal::Unavailable(_)
                    ))
                )
                && let Some(version) = self.detail.as_ref().map(|detail| detail.version)
            {
                return self.preview(version, false).into_iter().collect();
            }
            self.diagram = match reply {
                Ok(PanelReply::Artifacts(view)) => match *view {
                    Reply::ExportDiagram {
                        id,
                        version,
                        format: ArtifactDiagramFormat::Png,
                        base64,
                    } if self.detail.as_ref().is_some_and(|d| {
                        d.item.id == id && d.version == version && d.item.kind == "mermaid"
                    }) && base64.len()
                        <= ArtifactDiagramFormat::Png.max_bytes().div_ceil(3) * 4 =>
                    {
                        Diagram::Bytes(request, base64)
                    }
                    Reply::RenderedPage {
                        id,
                        version,
                        index,
                        more,
                        base64,
                    } if base64.len() <= ArtifactDiagramFormat::Png.max_bytes().div_ceil(3) * 4
                        && self.detail.as_ref().is_some_and(|d| {
                            d.item.id == id
                                && d.version == version
                                && d.page.is_some_and(|p| p.index == index)
                        }) =>
                    {
                        if let Some(page) = self.detail.as_mut().and_then(|d| d.page.as_mut()) {
                            page.more = more && index < u16::MAX;
                        }
                        Diagram::Bytes(request, base64)
                    }
                    _ => Diagram::Failed(None),
                },
                Ok(PanelReply::KnowledgeRefused(reason)) => {
                    Diagram::Failed(Some(Problem::Refused(reason)))
                }
                Err(reason) => Diagram::Failed(Some(Problem::Failed(reason))),
                _ => Diagram::Failed(None),
            };
            return Vec::new();
        }
        if self.mutation == Some(request) {
            self.mutation = None;
            if !self.open {
                return Vec::new();
            }
            let current = self.pending == Some(request);
            // Even a lost acknowledgement may follow a committed mutation. Only repeat the read.
            let refresh = self.page(0);
            if current {
                self.problem = match reply {
                    Ok(PanelReply::KnowledgeRefused(reason)) => Some(Problem::Refused(reason)),
                    Err(error) => Some(Problem::Failed(error)),
                    _ => None,
                };
            }
            return vec![refresh];
        }
        if self.pending != Some(request) {
            return Vec::new();
        }
        self.pending = None;
        let exporting = self.export_request.take();
        match reply {
            Ok(PanelReply::Artifacts(view)) => match *view {
                Reply::Page { items, next } => {
                    self.rows = items;
                    self.next = next;
                }
                Reply::Text {
                    id,
                    version,
                    text,
                    truncated,
                } => {
                    if let Some(detail) = self.detail.as_mut()
                        && detail.item.id == id
                        && detail.version == version
                    {
                        if detail.compare {
                            detail.diff_marks = diff_marks(&text);
                        }
                        detail.text = text.into();
                        detail.truncated = truncated;
                    }
                }
                Reply::ExportSource {
                    id,
                    version,
                    base64,
                } if exporting == Some((request, None)) => {
                    self.receive_export(id, version, None, base64)
                }
                Reply::ExportDiagram {
                    id,
                    version,
                    format,
                    base64,
                } if exporting == Some((request, Some(format))) => {
                    self.receive_export(id, version, Some(format), base64)
                }
                Reply::ExportSource { .. }
                | Reply::ExportDiagram { .. }
                | Reply::RenderedPage { .. } => {}
                Reply::Changed => {}
            },
            Ok(PanelReply::KnowledgeRefused(reason)) => {
                self.problem = Some(Problem::Refused(reason))
            }
            Err(error) => self.problem = Some(Problem::Failed(error)),
            _ => {}
        }
        Vec::new()
    }

    fn receive_export(
        &mut self,
        id: String,
        version: u32,
        format: Option<ArtifactDiagramFormat>,
        encoded: String,
    ) {
        if let Some(detail) = &self.detail
            && detail.item.id == id
            && detail.version == version
        {
            self.export = Some(Export {
                suggested_name: export_name(&detail.item, version, format),
                id,
                version,
                format,
                encoded,
            });
        }
    }
}

fn diff_marks(text: &str) -> Vec<(std::ops::Range<usize>, crate::diff::LineKind)> {
    use crate::diff::LineKind;
    let mut offset = 0;
    text.split_inclusive('\n')
        .enumerate()
        .filter_map(|(index, line)| {
            let start = offset;
            offset += line.len();
            let range = start..start + line.trim_end_matches(['\r', '\n']).len();
            let kind = if (index == 0 && line.starts_with("--- "))
                || (index == 1 && line.starts_with("+++ "))
                || line.starts_with("@@ ")
            {
                LineKind::Context
            } else if line.starts_with('+') {
                LineKind::Added
            } else if line.starts_with('-') {
                LineKind::Removed
            } else {
                return None;
            };
            Some((range, kind))
        })
        .collect()
}

fn export_name(item: &ArtifactRow, version: u32, format: Option<ArtifactDiagramFormat>) -> String {
    let extension =
        format
            .map(ArtifactDiagramFormat::extension)
            .unwrap_or(match item.kind.as_str() {
                "html" => "html",
                "markdown" => "md",
                "mermaid" => "mmd",
                _ => "txt",
            });
    let stem: String = item
        .title
        .chars()
        .take(64)
        .map(|ch| {
            if ch.is_alphanumeric() || ch == '-' || ch == '_' || ch == ' ' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let stem = stem.trim();
    let stem = if stem.is_empty() { "artifact" } else { stem };
    format!("{stem} v{version}.{extension}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(library: &mut Library, ask: RequestId) {
        let rows = vec![ArtifactRow {
            id: "report".into(),
            title: "Release report".into(),
            kind: "markdown".into(),
            latest: 3,
        }];
        library.answer(
            ask,
            Ok(PanelReply::Artifacts(Box::new(Reply::Page {
                items: rows,
                next: None,
            }))),
        );
    }

    fn changed(library: &mut Library, request: RequestId) -> Vec<PanelRequest> {
        library.answer(request, Ok(PanelReply::Artifacts(Box::new(Reply::Changed))))
    }

    fn opened_mermaid() -> Library {
        let mut library = Library::default();
        let list = library
            .open(Some(SessionId("diagram-session".into())))
            .remove(0);
        page(&mut library, list.request);
        library.rows[0].kind = "mermaid".into();
        library.select(0).unwrap();
        library
    }

    fn diagram_reply(
        id: &str,
        version: u32,
        format: ArtifactDiagramFormat,
    ) -> Result<PanelReply, ActionError> {
        Ok(PanelReply::Artifacts(Box::new(Reply::ExportDiagram {
            id: id.into(),
            version,
            format,
            base64: "AQ==".into(),
        })))
    }

    #[test]
    fn document_pages_match_the_requested_version_and_index() {
        let mut library = Library::default();
        let list = library.open(Some(SessionId("docs".into()))).remove(0);
        page(&mut library, list.request);
        library.select(0).unwrap();
        assert!(library.set_page_theme(ArtifactPageTheme::Dark).is_none());
        let first = library.toggle_diagram().unwrap();
        let reply = |index, more| {
            Ok(PanelReply::Artifacts(Box::new(Reply::RenderedPage {
                id: "report".into(),
                version: 3,
                index,
                more,
                base64: "AQ==".into(),
            })))
        };
        library.answer(first.request, reply(0, true));
        assert_eq!(library.take_diagram_bytes().unwrap().0, first.request);
        assert!(library.diagram_decoded(first.request, true));
        assert!(library.turn_page(false).is_none());
        let second = library.turn_page(true).unwrap();
        assert!(matches!(
            second.op,
            PanelOp::Artifacts(Request::RenderPage { index: 1, .. })
        ));
        library.answer(second.request, reply(0, false));
        assert!(matches!(library.diagram, Diagram::Failed(_)));
        let retry = library.retry_diagram().unwrap();
        let light = library.set_page_theme(ArtifactPageTheme::Light).unwrap();
        assert!(matches!(
            light.op,
            PanelOp::Artifacts(Request::RenderPage {
                index: 1,
                theme: Some(ArtifactPageTheme::Light),
                ..
            })
        ));
        library.answer(retry.request, reply(1, false));
        assert!(library.take_diagram_bytes().is_none());
        library.answer(light.request, reply(1, false));
        library.take_diagram_bytes().unwrap();
        assert!(library.diagram_decoded(light.request, true));
        assert!(library.turn_page(true).is_none());
        let previous = library.turn_page(false).unwrap();
        let old_version = library.adjacent(false).unwrap();
        library.answer(previous.request, reply(0, true));
        assert!(matches!(library.diagram, Diagram::Requested(id) if id == old_version.request));
        assert!(matches!(
            old_version.op,
            PanelOp::Artifacts(Request::RenderPage {
                version: 2,
                index: 0,
                ..
            })
        ));
    }

    #[test]
    fn a_shorter_document_after_a_theme_change_returns_to_its_first_page() {
        let mut library = Library::default();
        let list = library.open(None).remove(0);
        page(&mut library, list.request);
        library.rows[0].kind = "html".into();
        library.select(0).unwrap();
        library.request_image(3, 2).unwrap();
        library.problem = Some(Problem::Refused(super::super::Refusal::Changed));
        let repaint = library.set_page_theme(ArtifactPageTheme::Light).unwrap();
        let changed = || Ok(PanelReply::KnowledgeRefused(super::super::Refusal::Changed));
        let recovery = library.answer(repaint.request, changed());
        assert!(matches!(
            recovery.as_slice(),
            [PanelRequest {
                op: PanelOp::Artifacts(Request::RenderPage {
                    index: 0,
                    theme: Some(ArtifactPageTheme::Light),
                    ..
                }),
                ..
            }]
        ));
        assert!(library.problem.is_some());
        assert!(library.answer(recovery[0].request, changed()).is_empty());
        assert!(matches!(library.diagram, Diagram::Failed(_)));
    }

    #[test]
    fn only_the_latest_selection_waits_behind_a_running_renderer() {
        let mut library = opened_mermaid();
        let first = library.toggle_diagram().unwrap();
        assert!(library.admit(first.clone()).is_some());
        let older = library.adjacent(false).unwrap();
        assert!(library.admit(older).is_none());
        let latest = library.adjacent(false).unwrap();
        assert!(library.admit(latest.clone()).is_none());
        let queued = library.answer(
            first.request,
            diagram_reply("report", 3, ArtifactDiagramFormat::Png),
        );
        assert_eq!(queued.as_slice(), std::slice::from_ref(&latest));
        assert!(library.admit(latest.clone()).is_some());
        let stale = library.adjacent(true).unwrap();
        assert!(library.admit(stale).is_none());
        library.back();
        assert!(
            library
                .answer(
                    latest.request,
                    diagram_reply("report", 1, ArtifactDiagramFormat::Png)
                )
                .is_empty()
        );
        assert!(library.take_diagram_bytes().is_none());
    }

    #[test]
    fn opening_a_document_falls_back_to_readable_source_on_an_older_engine() {
        let mut library = Library::default();
        let list = library.open(None).remove(0);
        page(&mut library, list.request);
        let opening = library.open_item(0).unwrap();
        assert!(matches!(
            opening.op,
            PanelOp::Artifacts(Request::RenderPage {
                version: 3,
                index: 0,
                ..
            })
        ));
        let fallback = library.answer(
            opening.request,
            Ok(PanelReply::KnowledgeRefused(
                super::super::Refusal::Unsupported,
            )),
        );
        assert!(matches!(
            fallback.as_slice(),
            [PanelRequest {
                op: PanelOp::Artifacts(Request::Read {
                    version: Some(3),
                    ..
                }),
                ..
            }]
        ));
        assert!(matches!(library.diagram, Diagram::Source));
    }

    #[test]
    fn diagram_preview_and_save_have_separate_tickets_and_only_the_selected_version_can_paint() {
        use ArtifactDiagramFormat::Png;
        let mut library = opened_mermaid();
        let view = library.toggle_diagram().unwrap();
        assert!(matches!(
            view.op,
            PanelOp::Artifacts(Request::ExportDiagram {
                version: 3,
                format: Png,
                ..
            })
        ));
        library.answer(view.request, diagram_reply("report", 3, Png));
        assert!(library.export.is_none());
        let (old, _) = library.take_diagram_bytes().unwrap();
        let previous = library.adjacent(false).unwrap();
        assert!(matches!(
            previous.op,
            PanelOp::Artifacts(Request::ExportDiagram {
                version: 2,
                format: Png,
                ..
            })
        ));
        assert!(!library.diagram_decoded(old, true));
        library.answer(view.request, diagram_reply("report", 3, Png));
        assert!(matches!(library.diagram, Diagram::Requested(t) if t==previous.request));
        library.answer(previous.request, diagram_reply("report", 2, Png));
        let (current, _) = library.take_diagram_bytes().unwrap();
        assert!(
            library.diagram_decoded(current, true) && library.publication_selection().is_some()
        );
        let save = library.export_file(Some(Png)).unwrap();
        library.answer(save.request, diagram_reply("report", 2, Png));
        assert!(matches!(library.diagram,Diagram::Ready(t) if t==current));
        assert_eq!(library.export.take().unwrap().version, 2);
        let diff = library.compare().unwrap();
        assert!(matches!(
            diff.op,
            PanelOp::Artifacts(Request::Compare { from: 1, to: 2, .. })
        ));
        assert!(!library.diagram.shown());
    }

    #[test]
    fn diagram_retry_source_session_and_close_supersede_old_render_or_decode() {
        use ArtifactDiagramFormat::{Png, Svg};
        let mut library = opened_mermaid();
        let wrong = library.toggle_diagram().unwrap();
        library.answer(wrong.request, diagram_reply("report", 3, Svg));
        assert!(matches!(library.diagram, Diagram::Failed(_)));
        let again = library.retry_diagram().unwrap();
        library.answer(again.request, diagram_reply("other", 3, Png));
        assert!(library.take_diagram_bytes().is_none());
        let retry = library.retry_diagram().unwrap();
        library.answer(retry.request, diagram_reply("report", 3, Png));
        let (decoding, _) = library.take_diagram_bytes().unwrap();
        assert!(library.diagram_decoded(decoding, false));
        let retry = library.retry_diagram().unwrap();
        let source = library.toggle_diagram().unwrap();
        assert!(matches!(
            source.op,
            PanelOp::Artifacts(Request::Read {
                version: Some(3),
                ..
            })
        ));
        library.answer(retry.request, diagram_reply("report", 3, Png));
        assert!(!library.diagram.shown());
        let stale = library.toggle_diagram().unwrap();
        library
            .follow(Some(SessionId("new-session".into())))
            .unwrap();
        library.answer(stale.request, diagram_reply("report", 3, Png));
        assert!(library.take_diagram_bytes().is_none() && library.detail.is_none());
        let mut library = opened_mermaid();
        let stale = library.toggle_diagram().unwrap();
        library.answer(stale.request, diagram_reply("report", 3, Png));
        let (decoding, _) = library.take_diagram_bytes().unwrap();
        library.close();
        assert!(!library.diagram_decoded(decoding, true));
    }

    #[test]
    fn only_the_export_of_the_current_version_can_open_a_save_dialog() {
        let mut library = Library::default();
        let list = library.open(None).remove(0);
        page(&mut library, list.request);
        let read = library.select(0).unwrap();
        let reply = || {
            Ok(PanelReply::Artifacts(Box::new(Reply::ExportSource {
                id: "report".into(),
                version: 3,
                base64: "YQ==".into(),
            })))
        };
        library.answer(read.request, reply());
        assert!(library.export.is_none());
        let previous = library.export_source().unwrap();
        library.back();
        library.answer(previous.request, reply());
        assert!(library.export.is_none());
        let read = library.select(0).unwrap();
        library.answer(read.request, reply());
        let ask = library.export_source().unwrap();
        library.answer(ask.request, reply());
        let export = library.export.take().unwrap();
        assert_eq!(export.suggested_name, "Release report v3.md");
        assert_eq!(export.encoded, "YQ==");
        library.answer(ask.request, reply());
        assert!(library.export.is_none());
    }

    #[test]
    fn diagram_export_keeps_the_format_chosen_for_this_version() {
        let mut library = Library::default();
        let list = library.open(None).remove(0);
        page(&mut library, list.request);
        library.rows[0].kind = "mermaid".into();
        let read = library.select(0).unwrap();
        library.answer(
            read.request,
            Ok(PanelReply::Artifacts(Box::new(Reply::Text {
                id: "report".into(),
                version: 3,
                text: "graph TD".into(),
                truncated: false,
            }))),
        );
        let result = |format| {
            Ok(PanelReply::Artifacts(Box::new(Reply::ExportDiagram {
                id: "report".into(),
                version: 3,
                format,
                base64: "YQ==".into(),
            })))
        };
        let png = library
            .export_file(Some(ArtifactDiagramFormat::Png))
            .unwrap();
        library.answer(png.request, result(ArtifactDiagramFormat::Svg));
        assert!(library.export.is_none());
        let png = library
            .export_file(Some(ArtifactDiagramFormat::Png))
            .unwrap();
        library.answer(png.request, result(ArtifactDiagramFormat::Png));
        assert_eq!(
            library.export.unwrap().suggested_name,
            "Release report v3.png"
        );
    }

    #[test]
    fn a_lost_mutation_reply_refreshes_without_resending_the_action() {
        let mut library = Library::default();
        let list = library.open(None).remove(0);
        page(&mut library, list.request);
        let mutation = library.recycle().unwrap();
        let refresh = library.answer(mutation.request, Err(ActionError::Unavailable));
        assert_eq!(refresh.len(), 1);
        assert!(matches!(
            &refresh[0].op,
            PanelOp::Artifacts(Request::List { .. })
        ));
        assert!(library.problem.is_some());
        assert!(changed(&mut library, mutation.request).is_empty());
    }

    #[test]
    fn a_late_preview_or_page_cannot_replace_a_new_session_or_comparison() {
        let mut library = Library::default();
        let old = library.open(Some(SessionId("first".into()))).remove(0);
        let current = library.follow(None).unwrap();
        assert!(matches!(
            current.op,
            PanelOp::Artifacts(Request::List {
                session_id: None,
                ..
            })
        ));
        page(&mut library, old.request);
        assert!(library.rows.is_empty());
        page(&mut library, current.request);
        let read = library.select(0).unwrap();
        let diff = library.compare().unwrap();
        assert!(matches!(
            diff.op,
            PanelOp::Artifacts(Request::Compare { from: 2, to: 3, .. })
        ));
        let text = |body: &str| {
            Ok(PanelReply::Artifacts(Box::new(Reply::Text {
                id: "report".into(),
                version: 3,
                text: body.into(),
                truncated: true,
            })))
        };
        library.answer(diff.request, text("diff"));
        library.answer(read.request, text("old"));
        let detail = library.detail.as_ref().unwrap();
        assert!(detail.compare && detail.truncated);
        assert_eq!(detail.text.as_ref(), "diff");
        let previous = library.adjacent(false).unwrap();
        assert!(matches!(
            previous.op,
            PanelOp::Artifacts(Request::Compare { from: 1, to: 2, .. })
        ));
        let first = library.adjacent(false).unwrap();
        assert!(matches!(
            first.op,
            PanelOp::Artifacts(Request::Read {
                version: Some(1),
                ..
            })
        ));
        assert!(library.compare().is_none());
    }

    #[test]
    fn a_mutation_survives_navigation_and_refreshes_the_current_view_exactly_once() {
        let mut library = Library::default();
        let open = library.open(None).remove(0);
        page(&mut library, open.request);
        let trash = library.recycle().unwrap();
        assert!(matches!(
            trash.op,
            PanelOp::Artifacts(Request::Trash { .. })
        ));
        let bin = library.toggle_trash();
        page(&mut library, bin.request);
        assert!(library.recycle().is_none());
        let refreshed = changed(&mut library, trash.request).remove(0);
        assert!(matches!(
            refreshed.op,
            PanelOp::Artifacts(Request::List { trash: true, .. })
        ));
        assert!(changed(&mut library, trash.request).is_empty());
        page(&mut library, refreshed.request);
        let restore = library.recycle().unwrap();
        assert!(matches!(
            restore.op,
            PanelOp::Artifacts(Request::Restore { .. })
        ));
        library.close();
        let reopened = library.open(Some(SessionId("new".into()))).remove(0);
        let refresh = changed(&mut library, restore.request).remove(0);
        assert!(
            matches!(refresh.op,PanelOp::Artifacts(Request::List {session_id:Some(SessionId(ref id)),trash:false,..}) if id=="new")
        );
        page(&mut library, reopened.request);
        assert!(library.rows.is_empty());
        page(&mut library, refresh.request);
        assert_eq!(library.rows.len(), 1);
        assert!(changed(&mut library, restore.request).is_empty());
    }
}
