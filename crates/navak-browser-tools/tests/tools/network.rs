use super::{
    Decision, FakeHandle, SHOP, Scope, SitePattern, ToolError, json, policy, shop_target, tab, text,
};

#[tokio::test]
async fn network_requires_both_resource_addresses_before_reading_data() {
    let (mut t, h) = tab(shop_target());
    let p = policy();
    // Establish the current history entry before recording traffic.
    text(t.network(&p, None, false, 1).await);
    for (id, source, destination) in [
        ("external-request", "https://other.test/a", Some(SHOP)),
        ("external-response", SHOP, Some("https://other.test/b")),
        ("missing-response", SHOP, None),
        ("empty-response", SHOP, Some("")),
        ("visible", SHOP, Some(SHOP)),
    ] {
        h.push_event(
            "Network.requestWillBeSent",
            json!({
                "requestId":id, "request":{"url":source,"method":"GET"}
            }),
        );
        if let Some(url) = destination {
            h.push_event(
                "Network.responseReceived",
                json!({
                    "requestId":id, "response":{"url":url, "status":200}
                }),
            );
        }
    }
    let list = text(t.network(&p, None, false, 1).await);
    assert!(list.contains("visible GET 200"));
    assert!(!list.contains("older requests"), "{list}");
    for id in [
        "external-request",
        "external-response",
        "missing-response",
        "empty-response",
    ] {
        assert!(matches!(
            t.network(&p, Some(id), false, 1).await,
            Err(ToolError::UnknownRequest(_))
        ));
    }
    assert!(!h.was_called("Network.getResponseBody"));
}

fn completed_request(h: &FakeHandle, id: &str, source: &str, destination: &str) {
    h.push_event(
        "Network.requestWillBeSent",
        json!({"requestId": id, "request": {"method":"GET","url":source}}),
    );
    h.push_event(
        "Network.responseReceived",
        json!({"requestId": id, "response":{"url":destination,"status":200}}),
    );
}

#[tokio::test]
async fn network_rechecks_full_paths_and_ignores_oversized_addresses() {
    let (mut t, h) = tab(shop_target());
    let mut p = policy();
    text(t.network(&p, None, false, 1).await);
    let prefix = "x".repeat(230);
    let address = format!("{SHOP}{prefix}/private");
    completed_request(&h, "late-policy", SHOP, &address);
    completed_request(&h, "long-request", &address, SHOP);
    assert!(text(t.network(&p, None, false, 2).await).contains("late-policy"));
    let Some(pattern) = SitePattern::parse(&format!("shop.test/{prefix}/private")) else {
        panic!()
    };
    // The saved display prefix alone would pass after this rule change.
    p.set(pattern, Decision::Deny, Scope::Always);
    completed_request(
        &h,
        "oversized",
        SHOP,
        &format!("{SHOP}{}", "x".repeat(3000)),
    );
    let list = text(t.network(&p, None, false, 1).await);
    assert!(list.contains("(no requests)"), "{list}");
    for id in ["late-policy", "long-request", "oversized"] {
        assert!(matches!(
            t.network(&p, Some(id), false, 1).await,
            Err(ToolError::UnknownRequest(_))
        ));
    }
    assert!(!h.was_called("Network.getResponseBody"));
}

#[tokio::test]
async fn network_invalidates_old_documents_and_reused_ids() {
    let (mut t, h) = tab(shop_target());
    let p = policy();
    text(t.network(&p, None, false, 1).await);
    completed_request(&h, "reused", SHOP, SHOP);
    completed_request(&h, "stale", SHOP, SHOP);
    assert!(text(t.network(&p, None, false, 2).await).contains("reused"));
    h.client_redirect(SHOP);
    completed_request(&h, "reused", SHOP, SHOP);
    for id in ["reused", "stale"] {
        assert!(matches!(
            t.network(&p, Some(id), false, 1).await,
            Err(ToolError::UnknownRequest(_))
        ));
    }
    completed_request(&h, "duplicate", SHOP, SHOP);
    completed_request(&h, "duplicate", SHOP, SHOP);
    assert!(matches!(
        t.network(&p, Some("duplicate"), false, 1).await,
        Err(ToolError::UnknownRequest(_))
    ));
    assert!(!h.was_called("Network.getResponseBody"));
}

#[tokio::test]
async fn network_drops_private_metadata_from_raw_events() {
    let (mut t, h) = tab(shop_target());
    let p = policy();
    text(t.network(&p, None, false, 1).await);
    let raw = "https://private-user:private-pass@shop.test/item?private-query#private-fragment";
    let headers = json!({"X-Private-Name":"private-value","Content-Type":"text/plain; boundary=private-boundary","Accept":"private-media, application/json;q=private-param","Content-Encoding":"private-encoding","Content-Length":"private-length","Location":raw});
    h.push_event("Network.requestWillBeSent", json!({"requestId":"meta","request":{"url":raw,"method":"private-method","headers":headers},"type":"private-type"}));
    h.push_event("Network.responseReceived",json!({"requestId":"meta","response":{"url":raw,"mimeType":"private-mime","headers":headers,"status":200}}));
    h.push_event(
        "Network.loadingFailed",
        json!({"requestId":"meta","errorText":"private-error"}),
    );
    let list = text(t.network(&p, None, true, 1).await);
    let detail = text(t.network(&p, Some("meta"), false, 1).await);
    for output in [list, detail.clone()] {
        assert!(!output.to_lowercase().contains("private"), "{output}");
        assert!(output.contains("https://shop.test/item"));
    }
    assert!(detail.contains("Content-Type: text/plain"));
    assert!(detail.contains("Accept: application/json"));
}

#[tokio::test]
async fn network_discards_a_row_if_navigation_arrives_during_the_history_check() {
    let target = shop_target();
    let events = target.handle();
    let mut history_reads = 0;
    let (mut t, h) = tab(target.on_fn("Page.getNavigationHistory", move |_| {
        history_reads += 1;
        if history_reads == 2 {
            events.client_redirect(SHOP);
        }
        Ok(json!({"currentIndex":0, "entries":[{"id":1,"url":SHOP}]}))
    }));
    let p = policy();
    text(t.network(&p, None, false, 1).await);
    completed_request(&h, "old", SHOP, SHOP);
    assert!(matches!(
        t.network(&p, Some("old"), false, 1).await,
        Err(ToolError::UnknownRequest(_))
    ));
    assert!(!h.was_called("Network.getResponseBody"));
}

#[tokio::test]
async fn network_withholds_body_if_navigation_arrives_while_reading_it() {
    let target = shop_target();
    let events = target.handle();
    let (mut t, h) = tab(target.on_fn("Network.getResponseBody", move |_| {
        events.client_redirect(SHOP);
        Ok(json!({"body":"old document"}))
    }));
    let p = policy();
    text(t.network(&p, None, false, 1).await);
    completed_request(&h, "was-current", SHOP, SHOP);
    assert!(matches!(
        t.network(&p, Some("was-current"), false, 1).await,
        Err(ToolError::UnknownRequest(_))
    ));
    assert!(h.was_called("Network.getResponseBody"));
}

#[tokio::test]
async fn network_remembers_an_id_after_ring_eviction() {
    let (mut t, h) = tab(shop_target());
    let p = policy();
    text(t.network(&p, None, false, 1).await);
    completed_request(&h, "old", SHOP, SHOP);
    for i in 0..300 {
        completed_request(&h, &format!("filler{i}"), SHOP, SHOP);
    }
    completed_request(&h, "old", SHOP, SHOP);
    assert!(matches!(
        t.network(&p, Some("old"), false, 1).await,
        Err(ToolError::UnknownRequest(_))
    ));
    assert!(!h.was_called("Network.getResponseBody"));
}
