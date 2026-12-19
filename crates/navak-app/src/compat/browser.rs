//! Runtime status at the embedded browser's entry point. Reading the local
//! registration does not need a browser process.

use std::borrow::Cow;

use gpui_kit::base::Link;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};

use super::strings::CompatStrings;
use super::view::{CompatView, WEBVIEW_DOWNLOAD_PAGE};
use super::{Compat, CompatAction, WebViewRuntime};
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};

/// Stable names for the offscreen panel checks.
pub(crate) fn state_name(model: &Compat) -> &'static str {
    match model.runtime {
        WebViewRuntime::Checking => "checking",
        WebViewRuntime::Installed(_) => "installed",
        WebViewRuntime::Missing => "missing",
        WebViewRuntime::ReadFailed => "unreadable",
    }
}

fn message(runtime: &WebViewRuntime, s: &CompatStrings) -> Cow<'static, str> {
    match runtime {
        WebViewRuntime::Checking => s.running.into(),
        WebViewRuntime::Missing => s.runtime_missing.into(),
        WebViewRuntime::ReadFailed => s.runtime_read_failed.into(),
        WebViewRuntime::Installed(version) => format!("WebView2 {version}").into(),
    }
}

/// The active browser tab shares the Runtime probe with Compatibility.
pub(crate) fn render(
    view: &Entity<CompatView>,
    configs: AnyElement,
    scroll: &gpui_kit::ScrollHandle,
    s: &'static CompatStrings,
    t: &NavakTokens,
    panel_focus: &gpui_kit::FocusHandle,
    cx: &App,
) -> AnyElement {
    let runtime = &view.read(cx).model().runtime;
    let control = match runtime.action() {
        Some(CompatAction::OpenRuntimePage) => {
            let hover = t.surface.hover;
            let focus = t.border.focus;
            Some(
                Link::new("browser-runtime-page")
                    .href(WEBVIEW_DOWNLOAD_PAGE)
                    .accessibility_label(s.runtime_page_hint)
                    .key_context("BrowserRuntimeControl control=download")
                    .open_with(|url, _, _, cx| {
                        if std::env::var("NAVAK_TEST_OFFSCREEN").as_deref() == Ok("1") {
                            println!("BROWSER download={url}");
                        } else {
                            cx.open_url(url);
                        }
                    })
                    .flex()
                    .items_center()
                    .gap(px_rems(6))
                    .px(px_rems(8))
                    .h(px_rems(30))
                    .rounded(t.radius.md)
                    .border_1()
                    .border_color(t.border.control)
                    .text_role(t.font.body)
                    .text_color(t.text.primary)
                    .cursor_pointer()
                    .hover(move |state| state.bg(hover))
                    .focus_visible(move |state| state.border_color(focus))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(s.runtime_page_hint)
                            .build(window, cx)
                    })
                    .child(s.runtime_page)
                    .child(crate::ui::icon(
                        IconName::ExternalLink,
                        14,
                        t.text.secondary,
                    ))
                    .into_any_element(),
            )
        }
        Some(CompatAction::RetryRuntime) => {
            let view = view.clone();
            let panel_focus = panel_focus.clone();
            Some(
                Button::new("browser-runtime-retry")
                    .key_context("BrowserRuntimeControl control=retry")
                    .small()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .label(s.runtime_retry)
                    .accessibility_label(s.runtime_retry_hint)
                    .tooltip(s.runtime_retry_hint)
                    .on_click(move |_, window, cx| {
                        // The checking state removes this button.
                        window.focus(&panel_focus, cx);
                        view.update(cx, |view, cx| view.check_runtime(cx));
                        if std::env::var("NAVAK_TEST_OFFSCREEN").as_deref() == Ok("1") {
                            println!("BROWSER retry");
                        }
                    })
                    .into_any_element(),
            )
        }
        Some(CompatAction::CheckCli) | None => None,
    };
    let glyph = match runtime {
        WebViewRuntime::Missing | WebViewRuntime::ReadFailed => IconName::CircleAlert,
        _ => IconName::Globe,
    };
    let runtime_info = h_flex()
        .w_full()
        .gap(px_rems(8))
        .text_color(t.text.secondary)
        .child(Icon::new(glyph).small())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_role(t.font.body)
                .child(message(runtime, s).into_owned()),
        );
    let panel = v_flex()
        .id("browser-runtime")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .items_start()
        .p(px_rems(16))
        .gap(px_rems(8));
    if let Some(control) = control {
        // Put the recovery action first in keyboard and reading order.
        panel
            .child(runtime_info)
            .child(control)
            .child(configs)
            .into_any_element()
    } else {
        panel.child(configs).child(runtime_info).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[test]
    fn browser_explains_each_probe_outcome_in_both_languages() {
        for language in [Language::English, Language::Russian] {
            let strings = &language.strings().compat;
            for (runtime, text, action) in [
                (WebViewRuntime::Checking, strings.running, None),
                (
                    WebViewRuntime::Missing,
                    strings.runtime_missing,
                    Some(CompatAction::OpenRuntimePage),
                ),
                (
                    WebViewRuntime::ReadFailed,
                    strings.runtime_read_failed,
                    Some(CompatAction::RetryRuntime),
                ),
            ] {
                assert_eq!(message(&runtime, strings), text);
                assert_eq!(runtime.action(), action);
            }
            let installed = WebViewRuntime::Installed("131.0.2903.99".into());
            let explanation = message(&installed, strings);
            assert_eq!(explanation, "WebView2 131.0.2903.99");
            assert_eq!(installed.action(), None);
        }
    }
}
