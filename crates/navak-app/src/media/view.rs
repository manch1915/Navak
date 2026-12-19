//! Drawing pictures: a row of thumbnails under a message or a tool's
//! output, and the large view over the feed.
//!
//! A thumbnail is a box of [`thumb_box`]: its size comes from the
//! reference alone, so loading, the picture and a failure all take the same
//! room. The picture is scaled down into it, never up. Each thumbnail is a
//! button: Tab reaches it, Enter or a click opens the large view.

use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ImageSource, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, RenderImage, SharedString, Styled as _, StyledImage as _, Window, div, img,
    px,
};
use navak_core::event::ImageRef;

use super::{ImageFailure, MediaShared, Thumb, Viewer, thumb_size};
use crate::feed_view::row::{caption, icon, kib};
use crate::i18n::FeedStrings;
use crate::theme::NavakTokens;

/// Opens the large view of a picture.
pub type OpenImage = Arc<dyn Fn(ImageRef, &mut Window, &mut App)>;
/// Closes the large view.
pub type CloseViewer = Arc<dyn Fn(&mut Window, &mut App)>;

/// Smallest box a thumbnail takes, so a failure has room for its reason.
pub const MIN_BOX: (f32, f32) = (120., 56.);

/// The box a thumbnail of `image` takes, in logical pixels.
pub fn thumb_box(image: &ImageRef) -> (f32, f32) {
    let (w, h) = thumb_size(image.width, image.height);
    (w.max(MIN_BOX.0), h.max(MIN_BOX.1))
}

/// Physical pixels a thumbnail of `image` is decoded to at `scale`.
pub fn thumb_target(image: &ImageRef, scale: f32) -> (u32, u32) {
    let (w, h) = thumb_size(image.width, image.height);
    let scale = scale.clamp(1., 4.);
    ((w * scale).ceil() as u32, (h * scale).ceil() as u32)
}

/// Why a picture is not shown, in words.
pub fn reason(s: &FeedStrings, why: ImageFailure) -> &'static str {
    match why {
        ImageFailure::TooLarge => s.image_too_large,
        ImageFailure::Missing => s.image_missing,
        ImageFailure::Unsupported => s.image_unsupported,
        ImageFailure::Broken => s.image_broken,
        ImageFailure::Failed => s.image_failed,
    }
}

/// What a picture is: size in pixels and bytes.
pub fn label(s: &FeedStrings, image: &ImageRef) -> String {
    let size = match (image.width, image.height) {
        (Some(w), Some(h)) => format!(" · {w}×{h}"),
        _ => String::new(),
    };
    format!("{}{size} · {}", s.image, kib(s, image.bytes))
}

/// The thumbnails of `images`, or `None` when there are none. `key` makes
/// their ids unique in the feed; `on_open` opens the large view.
#[allow(clippy::too_many_arguments)]
pub fn thumbnails(
    t: &NavakTokens,
    s: &'static FeedStrings,
    media: &MediaShared,
    key: u64,
    images: &[ImageRef],
    scale: f32,
    on_open: OpenImage,
) -> Option<AnyElement> {
    if images.is_empty() {
        return None;
    }
    let mut row = h_flex().flex_wrap().items_start().gap(t.space.sm);
    for (n, image) in images.iter().enumerate() {
        let state = media.lock().observe(image, thumb_target(image, scale));
        let (w, h) = thumb_box(image);
        let inner = match state {
            Thumb::Ready(picture) => img(ImageSource::Render(picture))
                .w(px(w))
                .h(px(h))
                .object_fit(ObjectFit::ScaleDown)
                .into_any_element(),
            Thumb::Loading => div().size_full().into_any_element(),
            Thumb::Failed(why) => v_flex()
                .size_full()
                .p(t.space.xs)
                .gap(t.space.xxs)
                .items_center()
                .justify_center()
                .child(icon(IconName::TriangleAlert, t.text.tertiary))
                .child(caption(t, reason(s, why), t.text.secondary).text_center())
                .into_any_element(),
        };
        let boxed = div()
            .w(px(w))
            .h(px(h))
            .flex_shrink_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius.md)
            .bg(t.card.inset)
            .border_1()
            .border_color(t.card.border)
            .child(inner);
        let open = on_open.clone();
        let image = image.clone();
        let tip = SharedString::from(label(s, &image));
        row = row.child(
            v_flex()
                .gap(t.space.xxs)
                .child(
                    Button::new(("thumb", key << 8 | n as u64))
                        .text()
                        .child(boxed)
                        .on_click(move |_, window, cx| open(image.clone(), window, cx)),
                )
                .child(caption(t, tip, t.text.tertiary).max_w(px(w)).truncate()),
        );
    }
    Some(row.into_any_element())
}

/// The large view over the feed: the picture fitted to the room, its label
/// and a close button. `on_close` closes it.
pub fn overlay(
    t: &NavakTokens,
    s: &'static FeedStrings,
    viewer: &Viewer,
    on_close: CloseViewer,
) -> gpui_kit::Div {
    let body: AnyElement = match &viewer.state {
        Thumb::Ready(picture) => picture_element(picture.clone()),
        Thumb::Loading => caption(t, s.image_loading, t.text.secondary).into_any_element(),
        Thumb::Failed(why) => v_flex()
            .gap(t.space.xs)
            .items_center()
            .child(icon(IconName::TriangleAlert, t.text.tertiary))
            .child(caption(t, reason(s, *why), t.text.secondary))
            .into_any_element(),
    };
    let close = on_close.clone();
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .bg(t.surface.canvas.opacity(0.97))
        .child(
            v_flex()
                .size_full()
                .p(t.space.lg)
                .gap(t.space.sm)
                .child(
                    h_flex()
                        .gap(t.space.sm)
                        .items_center()
                        .child(caption(t, label(s, &viewer.image), t.text.secondary))
                        .child(div().flex_1())
                        .child(
                            Button::new("image-viewer-close")
                                .ghost()
                                .icon(IconName::Close)
                                .label(s.image_close)
                                .on_click(move |_, window, cx| close(window, cx)),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(body),
                ),
        )
}

fn picture_element(picture: Arc<RenderImage>) -> AnyElement {
    img(ImageSource::Render(picture))
        .size_full()
        .object_fit(ObjectFit::ScaleDown)
        .into_any_element()
}
