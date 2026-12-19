//! The real drawer and controls in GPUI's in-memory window.
use super::*;
use crate::side_panel::{Tab, view::SidePanelView};
use crate::theme::{Density, ThemeChoice};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Focusable as _, TestAppContext, WindowOptions};

#[gpui_kit::test]
fn slack_registered_app_keyboard_in_both_themes(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [ThemeChoice::Dark, ThemeChoice::Light] {
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                crate::theme::install(
                    crate::theme::embedded_themes().unwrap(),
                    theme,
                    Density::default(),
                    window.appearance(),
                    cx,
                );
                let strings = crate::i18n::Language::Russian.strings();
                let sidebar = cx.new(|cx| crate::sidebar::Sidebar::new(strings, window, cx));
                let requests =
                    cx.new(|cx| crate::requests_view::RequestsView::new(strings, window, cx));
                let switches = cx.new(|cx| crate::switches_view::SwitchesView::new(strings, cx));
                let compat = cx.new(|_| crate::compat::view::CompatView::new());
                cx.new(|cx| {
                    let mut panel =
                        SidePanelView::new(strings, sidebar, requests, switches, compat, cx);
                    panel.host.show(Tab::Mcp);
                    panel.mcp.show(0);
                    assert!(panel.mcp.open_connectors().is_some());
                    panel
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("select-slack", cx);
            view.update(cx, |panel, cx| {
                let request = panel.mcp.connectors.pending.unwrap().0;
                panel.mcp.on_answer(
                    request,
                    Ok(PanelReply::ConnectorStatus(state(
                        Phase::SetupRequired,
                        None,
                    ))),
                    0,
                );
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(
                window.find("slack-setup").label(),
                Some("Настроить приложение Slack")
            );
            let status = window.find("mcp-connector-status");
            assert_eq!(status.role(), Some(gpui_kit::Role::Status));
            assert_eq!(
                status.label(),
                Some("Адрес перенаправления приложения — http://127.0.0.1")
            );
            window.click("slack-setup", cx);
            window.render_frame(cx);
            let [id, secret] = view.read(cx).mcp.connectors.fields.clone().unwrap();
            assert!(id.read(cx).focus_handle(cx).is_focused(window));
            id.update(cx, |f, cx| f.set_value("app", window, cx));
            window.press("tab", cx);
            assert!(secret.read(cx).focus_handle(cx).is_focused(window));
            secret.update(cx, |f, cx| f.set_value("fixture", window, cx));
            assert_eq!(
                window.find("slack-save").label(),
                Some("Сохранить приложение")
            );
            window.press("tab", cx);
            window.press("enter", cx);
            assert!(view.read(cx).mcp.connectors.fields.is_none());
            assert_eq!(
                view.read(cx).mcp.connectors.pending.unwrap().1,
                Operation::Configure
            );
        })
        .unwrap();
    }
}
