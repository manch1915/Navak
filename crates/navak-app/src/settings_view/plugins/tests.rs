use super::*;
use gpui_kit::{TestAppContext, WindowOptions};

#[gpui_kit::test]
fn late_panel_replies_and_new_grants_never_install_the_old_snapshot(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let page = cx.update(|cx| cx.new(|_| Page::default()));
    let (handle, _) = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            crate::theme::install(
                crate::theme::embedded_themes().unwrap(),
                crate::theme::ThemeChoice::Dark,
                crate::theme::Density::default(),
                window.appearance(),
                cx,
            );
            PluginPanel::installed(
                PanelTree {
                    root: Node::Divider,
                    node_count: 1,
                },
                navak_redact::Lang::En,
                window,
                cx,
            )
            .unwrap()
        })
        .unwrap()
    });
    cx.update_window(handle,|_,window,cx|page.update(cx,|page,cx|{
        let plugin:PluginInfo=serde_json::from_value(serde_json::json!({"id":"hello","name":"Hello","version":"1.0.0","publisher":"fixture","digest":"test","review":"A","operations":[],"http_hosts":[],"installed":true,"trusted":true,"enabled":true,"panels":[["greeting","Greeting"]]})).unwrap();
        let select=Choice::Panel("hello".into(),"A".into(),"greeting".into());
        let reply=||Ok(PanelReply::Plugins(Box::new(PluginResult::Panel{panel:serde_json::json!({"root":{"kind":"text","text":"private fixture"},"node_count":1})})));
        page.visible=true;page.selected=Some(plugin.clone());
        page.choose(&select,cx);
        let stale=page.pending.as_ref().unwrap().0;
        page.visible=false;
        page.invalidate(cx);
        page.answer(stale,reply(),navak_redact::Lang::En,window,cx);
        assert!(page.cached.is_none() && page.candidate.is_none());
        page.visible=true;page.selected=Some(plugin.clone());
        page.choose(&select,cx);
        page.answer(stale,reply(),navak_redact::Lang::En,window,cx);
        assert!(page.candidate.is_none());
        let current=page.pending.as_ref().unwrap().0;
        page.answer(current,reply(),navak_redact::Lang::En,window,cx);
        assert!(page.candidate.is_some() && page.cached.is_none());
        let receipt=page.pending.as_ref().unwrap().0;
        let mut replacement=plugin;
        replacement.review="B".into();
        page.answer(receipt,Ok(PanelReply::Plugins(Box::new(PluginResult::Page{plugins:vec![replacement],next_after:None}))),navak_redact::Lang::En,window,cx);
        assert!(page.selected.is_none() && page.candidate.is_none() && page.cached.is_none());
    })).unwrap();
}

#[test]
fn installed_panels_with_unsigned_controls_are_rejected() {
    let tree = PanelTree {
        root: Node::List {
            children: vec![Node::Button {
                label: "Save".into(),
                action: "save".into(),
                payload: String::new(),
            }],
        },
        node_count: 2,
    };
    assert!(!displayable(&tree));
}

#[gpui_kit::test]
fn switching_sessions_drops_the_pending_readable_panel(cx: &mut TestAppContext) {
    use navak_core::model::SessionId;
    let first = SessionId("11111111-1111-4111-8111-111111111111".into());
    let other = SessionId("22222222-2222-4222-8222-222222222222".into());
    let mut plugin: PluginInfo = serde_json::from_value(serde_json::json!({
        "id":"reader","name":"Reader","version":"1.0.0","publisher":"fixture","digest":"test",
        "review":"A","operations":["read-session"],"http_hosts":[],
        "installed":true,"trusted":true,"enabled":true,"panels":[["feed","Feed"]]
    }))
    .unwrap();
    assert!(eligible(&plugin));
    let mut writer = plugin.clone();
    writer.operations = vec!["send-to-session".into()];
    assert!(eligible(&writer) && command_uses_session(&writer) && !reads_session(&writer));
    writer.operations.push("send-to-session".into());
    assert!(!eligible(&writer));
    let mut web = plugin.clone();
    web.operations.clear();
    web.http_hosts = vec!["api.example.test".into()];
    assert!(eligible(&web) && !command_uses_session(&web) && !reads_session(&web));
    web.operations.push("outbox-propose".into());
    assert!(eligible(&web) && command_uses_session(&web) && !reads_session(&web));
    web.operations.push("unknown".into());
    assert!(!eligible(&web));
    plugin.operations.push("storage".into());
    assert!(eligible(&plugin));
    let page = cx.update(|cx| {
        cx.new(|_| Page {
            visible: true,
            selected: Some(plugin),
            session: Some(first.clone()),
            ..Default::default()
        })
    });
    cx.update(|cx| page.update(cx, |page,cx| {
        page.choose(&Choice::Panel("reader".into(),"A".into(),"feed".into()),cx);
        assert!(matches!(&page.pending, Some((_, PluginRequest::InSession { session, .. })) if session == &first));
        page.follow_session(Some(other.clone()),cx);
        assert!(page.pending.is_none() && page.selected.is_none() && page.candidate.is_none() && page.cached.is_none());
        assert_eq!(page.session,Some(other));
    }));
}
