//! Decode a single in-memory PNG for the visible artifact. No image loader reads a path or URL.
use super::super::artifacts::Diagram;
use super::*;
use gpui_kit::{ImageSource, ObjectFit, RenderImage, StyledImage as _, Task, img};
use navak_ipc::ArtifactDiagramFormat;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct DiagramImage {
    job: Option<(RequestId, Task<()>)>,
    pixels: Option<(RequestId, Arc<RenderImage>)>,
}

fn decode(encoded: String) -> Option<crate::media::Decoded> {
    // Match the owner's renderer. The PNG header is checked before allocating a pixel buffer.
    let max = ArtifactDiagramFormat::Png.max_bytes();
    if encoded.len() > max.div_ceil(3) * 4 {
        return None;
    }
    let bytes = crate::media::from_base64_in_place(encoded).ok()?;
    if bytes.len() > max {
        return None;
    }
    let (width, height) = dimensions(&bytes)?;
    let picture = crate::media::scale_bytes(&bytes, width, height).ok()?;
    (picture.width == width && picture.height == height).then_some(picture)
}

fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR") {
        return None;
    }
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    if !(1..=2048).contains(&width) || !(1..=2048).contains(&height) || width * height > 1_048_576 {
        return None;
    }
    Some((width, height))
}

impl KnowledgeView {
    pub(super) fn decode_diagram(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some((ticket, encoded)) = self.artifacts.take_diagram_bytes() else {
            return;
        };
        let executor = cx.background_executor().clone();
        let job = cx.spawn_in(window, async move |this, cx| {
            let decoded = executor
                .spawn(async move {
                    static ONE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
                    let _permit = ONE.acquire().await.ok()?;
                    decode(encoded)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.screen != Some(Screen::Artifacts) || this.publication.sheet.is_some() {
                    return;
                }
                if !this.artifacts.diagram_decoded(ticket, decoded.is_some()) {
                    return;
                }
                if let Some((_, old)) = this.diagram_image.pixels.take() {
                    cx.drop_image(old, Some(window));
                }
                this.diagram_image.pixels = decoded
                    .and_then(crate::media::render_image)
                    .map(|pixels| (ticket, pixels));
                if this.diagram_image.pixels.is_none() {
                    this.artifacts.diagram = Diagram::Failed(None);
                }
                cx.notify();
            });
        });
        self.diagram_image.job = Some((ticket, job));
    }

    pub(super) fn release_diagram(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.diagram_image.job = None;
        if let Some((_, pixels)) = self.diagram_image.pixels.take() {
            cx.drop_image(pixels, Some(window));
        }
    }

    pub(super) fn sync_diagram(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.screen == Some(Screen::Artifacts) && self.publication.sheet.is_none();
        if !visible {
            if self.artifacts.diagram.shown()
                && !matches!(self.artifacts.diagram, Diagram::Failed(_))
            {
                self.artifacts.diagram = Diagram::Suspended;
            }
            self.release_diagram(window, cx);
            return;
        }
        let theme = if cx.tokens().is_dark() {
            navak_ipc::ArtifactPageTheme::Dark
        } else {
            navak_ipc::ArtifactPageTheme::Light
        };
        let request = self.artifacts.set_page_theme(theme);
        self.emit_all(request, cx);
        if self.diagram_image.job.as_ref().is_some_and(
            |(id, _)| !matches!(self.artifacts.diagram,Diagram::Decoding(wanted) if *id==wanted),
        ) {
            self.diagram_image.job = None;
        }
        if self.diagram_image.pixels.as_ref().is_some_and(
            |(id, _)| !matches!(self.artifacts.diagram,Diagram::Ready(wanted) if *id==wanted),
        ) && let Some((_, pixels)) = self.diagram_image.pixels.take()
        {
            cx.drop_image(pixels, Some(window));
        }
        // The publication sheet releases the texture while it covers the diagram.
        if matches!(self.artifacts.diagram, Diagram::Suspended) {
            let ask = self.artifacts.refresh_image();
            self.emit_all(ask, cx);
        }
    }
}

impl DiagramImage {
    pub(super) fn has(&self, ticket: RequestId) -> bool {
        self.pixels.as_ref().is_some_and(|(id, _)| *id == ticket)
    }
    pub(super) fn element(
        &self,
        ticket: RequestId,
        label: String,
        document_width: Option<u16>,
    ) -> Option<AnyElement> {
        let (_, pixels) = self.pixels.as_ref().filter(|(id, _)| *id == ticket)?;
        let image = img(ImageSource::Render(pixels.clone())).size_full();
        if let Some(width) = document_width {
            return Some(
                div()
                    .id("artifact-document-image")
                    .role(gpui_kit::Role::Image)
                    .aria_label(label)
                    .w_full()
                    .h(px_rems(width))
                    .flex_none()
                    .child(image.object_fit(ObjectFit::Contain))
                    .into_any_element(),
            );
        }
        Some(
            div()
                .id("artifact-diagram-image")
                .role(gpui_kit::Role::Image)
                .aria_label(label)
                .flex_1()
                .min_h_0()
                .w_full()
                .p(px_rems(frame::PAD_PX))
                .child(image.object_fit(ObjectFit::ScaleDown))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    #[gpui_kit::test]
    fn covering_and_closing_a_diagram_release_its_image(cx: &mut gpui_kit::TestAppContext) {
        use navak_ipc::{ArtifactLibraryReply, ArtifactRow};
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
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
                    .open(Some(SessionId("fixture".into())))
                    .remove(0);
                this.artifacts.answer(
                    list.request,
                    Ok(PanelReply::Artifacts(Box::new(
                        ArtifactLibraryReply::Page {
                            items: vec![ArtifactRow {
                                id: "metrics".into(),
                                title: "Flow".into(),
                                kind: "mermaid".into(),
                                latest: 2,
                            }],
                            next: None,
                        },
                    ))),
                );
                this.artifacts.select(0).unwrap();
                let ticket = this.artifacts.toggle_diagram().unwrap().request;
                this.artifacts.diagram = Diagram::Ready(ticket);
                let pixels = crate::media::render_image(crate::media::Decoded {
                    width: 1,
                    height: 1,
                    bgra: vec![255; 4],
                    peak_raster: 4,
                })
                .unwrap();
                let weak = Arc::downgrade(&pixels);
                this.diagram_image.pixels = Some((ticket, pixels));
                let selection = this.artifacts.publication_selection().unwrap();
                this.open_publication(&selection, window, cx);
                this.sync_diagram(window, cx);
                assert!(
                    weak.upgrade().is_none()
                        && matches!(this.artifacts.diagram, Diagram::Suspended)
                );
                this.dismiss_publication();
                this.sync_diagram(window, cx);
                assert!(matches!(this.artifacts.diagram,Diagram::Requested(next) if next!=ticket));
                this.hide(window, cx);
                assert!(!this.artifacts.diagram.shown() && this.diagram_image.pixels.is_none());
            })
        })
        .unwrap();
    }

    #[test]
    fn diagram_png_checks_wire_signature_and_pixel_budget_before_decoding() {
        let header = |w: u32, h: u32| {
            [
                b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".as_slice(),
                &w.to_be_bytes(),
                &h.to_be_bytes(),
            ]
            .concat()
        };
        assert_eq!(dimensions(&header(2048, 512)), Some((2048, 512)));
        for (w, h) in [
            (0, 1),
            (1, 0),
            (2049, 1),
            (1, 2049),
            (2048, 513),
            (u32::MAX, u32::MAX),
        ] {
            assert_eq!(dimensions(&header(w, h)), None);
        }
        assert!(decode(STANDARD.encode(b"<svg/>")).is_none());
        assert!(decode(STANDARD.encode(header(12, 6))).is_none());
        assert!(
            decode("A".repeat(ArtifactDiagramFormat::Png.max_bytes().div_ceil(3) * 4 + 1))
                .is_none()
        );
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(12, 6)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let result = decode(STANDARD.encode(bytes.into_inner())).unwrap();
        assert_eq!(
            (result.width, result.height, result.bgra.len()),
            (12, 6, 12 * 6 * 4)
        );
    }
}
