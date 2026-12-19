//! The status bar of the window in every state of the link to the engine,
//! built by the same functions the window uses.

use gpui_kit::component::v_flex;
use gpui_kit::{AnyElement, App, IntoElement, ParentElement as _, Styled as _, Window, div};
use navak_app::engine::{LinkState, UnavailableReason};
use navak_app::window::{link_indicator, status_bar};

use super::common::note;
use crate::registry::{Page, PageContext};

pub(crate) const PAGE: Page = Page {
    id: "link",
    title: |strings| strings.page_link,
    render,
};

/// Every state the bridge can report, with a version where it shows one.
pub(crate) fn states() -> Vec<LinkState> {
    let mut states = vec![
        LinkState::Connecting,
        LinkState::Reconnecting,
        LinkState::Connected {
            engine_version: env!("CARGO_PKG_VERSION").to_owned(),
        },
        LinkState::Connected {
            engine_version: String::new(),
        },
    ];
    states.extend(
        [
            UnavailableReason::NotRunning,
            UnavailableReason::Busy,
            UnavailableReason::Incompatible,
            UnavailableReason::ConnectionLost,
            UnavailableReason::LaunchFailed,
            UnavailableReason::Failed,
        ]
        .map(LinkState::Unavailable),
    );
    states
}

fn render(ctx: &PageContext<'_>, _window: &mut Window, _cx: &mut App) -> AnyElement {
    let tokens = ctx.tokens;
    v_flex()
        .gap(tokens.space.lg)
        .child(note(tokens, ctx.strings.link_note))
        .child(
            v_flex()
                .gap(tokens.space.md)
                .children(states().into_iter().map(|link| {
                    // Each bar sits on the canvas exactly as at the bottom
                    // of the window, with its hairline on top.
                    div()
                        .border_1()
                        .border_color(tokens.border.hairline)
                        .child(status_bar(tokens).left(link_indicator(
                            ctx.app_strings,
                            tokens,
                            &link,
                        )))
                })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_unavailable_reason_and_both_connected_forms_are_shown() {
        let states = states();
        assert_eq!(states.len(), 10);
        let unavailable = states
            .iter()
            .filter(|state| matches!(state, LinkState::Unavailable(_)))
            .count();
        assert_eq!(unavailable, 6);
    }
}
