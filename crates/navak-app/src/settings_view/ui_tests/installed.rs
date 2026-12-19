//! Drive the installed-panel picker with real GPUI key dispatch.
use super::*;
use crate::engine::{PanelOp, PanelReply, PanelRequest};
use navak_ipc::{PluginInfo, PluginRequest, PluginResult};
use std::collections::VecDeque;

fn info() -> PluginInfo {
    serde_json::from_value(serde_json::json!({
        "id":"hello","name":"Hello","version":"0.1.0","publisher":"fixture","digest":"fixture",
        "review":"test-revision","operations":[],"http_hosts":[],"installed":true,"enabled":true,"trusted":true
    })).unwrap()
}

fn fixture(op: PluginRequest) -> PluginResult {
    match op {
        PluginRequest::List { .. } => PluginResult::Page {
            plugins: vec![info()],
            next_after: None,
        },
        PluginRequest::ListPanels { id, review } => {
            let mut plugin = info();
            assert_eq!((id, review), (plugin.id.clone(), plugin.review.clone()));
            plugin.panels.push(("greeting".into(), "Greeting".into()));
            PluginResult::Package { plugin }
        }
        PluginRequest::RenderPanel { id, review, panel } => {
            assert_eq!(
                (id.as_str(), review.as_str(), panel.as_str()),
                ("hello", "test-revision", "greeting")
            );
            PluginResult::Panel {
                panel: serde_json::json!({"root":{"kind":"text","text":"Fixture greeting"},"node_count":1}),
            }
        }
        _ => panic!("unexpected plugin operation"),
    }
}

fn exercise(
    cx: &mut TestAppContext,
    text: &str,
    mut run: impl FnMut(PluginRequest) -> PluginResult,
) {
    let page = cx.update(|cx| cx.new(|_| super::super::plugins::Page::default()));
    let (window, harness, _, _) = open_with_installed(
        cx,
        false,
        crate::voice_models::VoiceModels::fixture(None).0,
        None,
        Some(page.clone()),
    );
    let requests = Rc::new(RefCell::new(VecDeque::<PanelRequest>::new()));
    cx.update(|cx| {
        let requests = requests.clone();
        cx.subscribe(&page, move |_, request: &PanelRequest, _| {
            requests.borrow_mut().push_back(request.clone())
        })
        .detach();
    });
    // Settings opens with its normal section picker. Walk from Appearance to Extensions.
    press(cx, window, "ctrl-,");
    for _ in 0..4 {
        press(cx, window, "down")
    }
    let mut calls = 0;
    let mut deliver = |cx: &mut TestAppContext| {
        let req = requests
            .borrow_mut()
            .pop_front()
            .expect("request from the picker");
        let PanelOp::Plugins(op) = req.op else {
            panic!("unexpected transport")
        };
        if matches!(op, PluginRequest::RenderPanel { .. }) {
            calls += 1
        }
        let reply = run(op);
        cx.update_window(window, |_, window, cx| {
            page.update(cx, |p, cx| {
                p.answer(
                    req.request,
                    Ok(PanelReply::Plugins(Box::new(reply))),
                    navak_redact::Lang::En,
                    window,
                    cx,
                )
            });
            window.render_frame(cx);
        })
        .unwrap();
    };
    deliver(cx);
    press(cx, window, "right");
    press(cx, window, "enter");
    deliver(cx);
    press(cx, window, "down");
    press(cx, window, "enter");
    deliver(cx);
    deliver(cx); // The component is still enabled at this revision.
    cx.update_window(window, |_, window, cx| {
        for _ in 0..120 {
            window.refresh();
            window.render_frame(cx);
            assert_eq!(window.find(("plugin-text", 0usize)).label(), Some(text));
        }
    })
    .unwrap();
    cx.update(|cx| {
        let prints = navak_redact::Fingerprints::build(
            &navak_redact::KnownSecrets::from_values([text]),
            [91; 32],
        );
        cx.set_global(crate::secrets::Redaction {
            on: false,
            known: Some(Arc::new(crate::secrets::Known::new(prints, false))),
        });
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let node = window.find(("plugin-text", 0usize));
        assert!(
            node.label()
                .is_some_and(|label| !label.is_empty() && !label.contains(text))
        );
    })
    .unwrap();
    assert!(requests.borrow().is_empty());
    assert_eq!(calls, 1);
    press(cx, window, "escape");
    press(cx, window, "escape");
    press(cx, window, "escape");
    assert!(!settings(cx, &harness).read_with(cx, |p, _| p.is_open()));
}

#[gpui_kit::test]
fn installed_panel_uses_one_render_request_across_120_frames(cx: &mut TestAppContext) {
    exercise(cx, "Fixture greeting", fixture);
}

#[gpui_kit::test]
#[ignore = "requires an isolated, running engine with the signed Hello fixture enabled"]
fn installed_panel_from_a_real_signed_hello(cx: &mut TestAppContext) {
    let pipe = std::env::var("NAVAK_TEST_PANEL_PIPE").unwrap();
    assert!(pipe.starts_with(r"\\.\pipe\navak-test-"));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut config = navak_ipc::ClientConfig::new("navak-app", env!("CARGO_PKG_VERSION"));
    config.pipe_name = pipe;
    let client = runtime
        .block_on(navak_ipc::Client::connect_with(config))
        .unwrap();
    exercise(cx, "Hello from Navak!", |op| {
        runtime.block_on(client.plugins(op)).unwrap()
    });
}
