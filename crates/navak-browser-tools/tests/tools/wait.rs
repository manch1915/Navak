use super::*;
use navak_browser_tools::{CdpEvent, CdpFuture, CdpTarget};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn wait_reads_visible_text_without_replacing_existing_refs() {
    let layout = json!({"documents":[{"nodes":{"backendNodeId":[20]},"layout":{"nodeIndex":[0],"bounds":[[2,4,50,18]]}}]});
    let (mut t, h) = tab(shop_target().on("DOMSnapshot.captureSnapshot", layout));
    let p = policy();
    let snapshot = text(t.snapshot(&p, false, None).await);
    assert!(snapshot.contains("[ref=e1]"));
    assert_eq!(
        text(call_tool(&mut t, &p, "browser_wait", &json!({"text":"Buy"})).await),
        "ready"
    );
    assert!(t.hover(&p, "e1").await.is_ok());
    let before = input_calls(&h);
    assert!(matches!(
        call_tool(
            &mut t,
            &p,
            "browser_wait",
            &json!({"text":"hidden instructions","timeout_ms":15})
        )
        .await,
        Err(ToolError::WaitTimedOut)
    ));
    assert_eq!(input_calls(&h), before);
}

#[tokio::test]
async fn wait_address_checks_only_public_locations() {
    let (mut t, h) = tab(shop_target());
    let p = policy();
    h.client_redirect("https://shop.test/sale?private-cursor=2#selection");
    assert_eq!(
        text(
            call_tool(
                &mut t,
                &p,
                "browser_wait",
                &json!({"url":"https://shop.test/sale"})
            )
            .await
        ),
        "ready"
    );
    assert!(matches!(
        call_tool(
            &mut t,
            &p,
            "browser_wait",
            &json!({"url":"https://shop.test/sale?private-cursor=2"})
        )
        .await,
        Err(ToolError::InvalidArgs(_))
    ));
    assert!(matches!(
        call_tool(
            &mut t,
            &p,
            "browser_wait",
            &json!({"url":"https://accounts.google.com/"})
        )
        .await,
        Err(ToolError::SiteDenied { .. })
    ));
    assert!(input_calls(&h).is_empty());
}

fn network_target(send_main: bool, changed: bool) -> FakeTarget {
    let t = shop_target();
    let h = t.handle();
    let enabled = Arc::new(AtomicUsize::new(0));
    let version = enabled.clone();
    t.on_fn("Page.getFrameTree",move |_|{
        let loader=if changed && version.load(Ordering::SeqCst)>0 {"replaced"}else{"current"};
        Ok(json!({"frameTree":{"frame":{"id":"main","loaderId":loader,"url":SHOP,"securityOrigin":"https://shop.test"}}}))
    }).on_fn("Page.setLifecycleEventsEnabled",move |args|{
        assert_eq!(*args,json!({"enabled":true}));enabled.fetch_add(1,Ordering::SeqCst);
        for (frame,loader) in [("child","current"),("main","old")]{
            h.push_event("Page.lifecycleEvent",json!({"name":"networkIdle","frameId":frame,"loaderId":loader}));
        }
        if send_main{h.push_event("Page.lifecycleEvent",json!({"name":"networkIdle","frameId":"main","loaderId":"current"}))}
        Ok(json!({}))
    })
}

#[tokio::test]
async fn network_idle_requires_the_confirmed_main_loader() {
    let p = policy();
    let (mut correct, h) = tab(network_target(true, false));
    assert_eq!(
        text(
            call_tool(
                &mut correct,
                &p,
                "browser_wait",
                &json!({"network_idle":true})
            )
            .await
        ),
        "ready"
    );
    assert!(input_calls(&h).is_empty());
    let (mut wrong, _) = tab(network_target(false, false));
    assert!(matches!(
        call_tool(
            &mut wrong,
            &p,
            "browser_wait",
            &json!({"network_idle":true,"timeout_ms":25})
        )
        .await,
        Err(ToolError::WaitTimedOut)
    ));
    let (mut changed, _) = tab(network_target(true, true));
    assert!(matches!(
        call_tool(
            &mut changed,
            &p,
            "browser_wait",
            &json!({"network_idle":true})
        )
        .await,
        Err(ToolError::DiagnosticsUnavailable)
    ));
}

struct Stalled(FakeTarget);
impl CdpTarget for Stalled {
    fn call<'a>(&'a mut self, method: &'a str, params: Value) -> CdpFuture<'a, Value> {
        if method == "Accessibility.getFullAXTree" {
            return Box::pin(std::future::pending());
        }
        self.0.call(method, params)
    }
    fn next_event(&mut self, wait: Duration) -> CdpFuture<'_, Option<CdpEvent>> {
        self.0.next_event(wait)
    }
}

#[tokio::test]
async fn wait_timeout_releases_a_stalled_target_call() {
    let mut t = BrowserTab::new(
        Stalled(shop_target()),
        TabContext {
            session: "wait".into(),
            autonomous: false,
        },
    );
    let p = policy();
    assert!(matches!(
        call_tool(
            &mut t,
            &p,
            "browser_wait",
            &json!({"text":"Buy","timeout_ms":20})
        )
        .await,
        Err(ToolError::WaitTimedOut)
    ));
    assert_eq!(
        text(call_tool(&mut t, &p, "browser_wait", &json!({"url":SHOP})).await),
        "ready"
    );
}

#[tokio::test]
async fn wait_rejects_invalid_conditions_before_attaching() {
    let (mut t, h) = tab(shop_target());
    let p = policy();
    for args in [
        json!({}),
        json!({"text":"","timeout_ms":3}),
        json!({"network_idle":false}),
        json!({"url":SHOP,"text":"Buy"}),
        json!({"text":"Buy","timeout_ms":10_001}),
        json!({"url":"file:///private"}),
        json!({"network_idle":true,"selector":"body"}),
    ] {
        assert!(matches!(
            call_tool(&mut t, &p, "browser_wait", &args).await,
            Err(ToolError::InvalidArgs(_))
        ));
    }
    assert!(h.calls().is_empty());
}

#[tokio::test]
async fn wait_does_not_confirm_a_label_without_layout_evidence() {
    let (mut t, _) = tab(shop_target());
    let p = policy();
    assert!(matches!(
        call_tool(
            &mut t,
            &p,
            "browser_wait",
            &json!({"text":"Buy","timeout_ms":40})
        )
        .await,
        Err(ToolError::WaitTimedOut)
    ));
}
