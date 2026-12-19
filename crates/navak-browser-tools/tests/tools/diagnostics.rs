use super::*;
use navak_redact::{Lang, LiveRedactor, Rules, SharedKnown};
use std::sync::Arc;

fn protection(known: &SharedKnown) -> Arc<LiveRedactor> {
    Arc::new(LiveRedactor::new(Rules::empty(), known.clone(), Lang::En))
}

fn response(h: &FakeHandle, id: &str, mime: &str) {
    h.push_event("Network.requestWillBeSent",json!({"requestId":id,"type":"Fetch","request":{"method":"GET","url":"https://shop.test/public"}}));
    h.push_event("Network.responseReceived",json!({"requestId":id,"response":{"status":200,"url":"https://shop.test/public","mimeType":mime}}));
}

#[tokio::test]
async fn allowed_locations_omit_credentials_and_check_decoded_names_before_display()
-> Result<(), ToolError> {
    let (mut browser, _) = tab(shop_target());
    let known = SharedKnown::new();
    known.add(["private-label"]);
    browser.set_redactor(protection(&known));
    let p = policy();
    let out = text(
        browser
            .navigate(
                &p,
                "https://reader:sample@shop.test/%70rivate-label?session=fixture#fragment",
            )
            .await,
    );
    assert!(out.contains("https://shop.test"));
    for hidden in [
        "reader",
        "sample",
        "rivate-label",
        "session=fixture",
        "#fragment",
    ] {
        assert!(!out.contains(hidden));
    }
    let snap = text(browser.snapshot(&p, false, None).await);
    assert!(!snap.contains("rivate-label") && !snap.contains("session=fixture"));
    let safe = text(
        browser
            .navigate(&p, "https://shop.test/manual/start?cursor=1")
            .await,
    );
    assert!(safe.contains("https://shop.test/manual/start") && !safe.contains("cursor="));
    Ok(())
}

#[tokio::test]
async fn a_snapshot_masks_the_entire_accessible_name_before_the_label_limit() {
    let known = SharedKnown::new();
    known.add(["synthetic-long-label"]);
    let ax = json!({"nodes":[{"nodeId":"1","backendDOMNodeId":1,"role":{"value":"button"},"name":{"value":format!("{}synthetic-long-label","x".repeat(190))}}]});
    let (mut browser, _) = tab(shop_target().on("Accessibility.getFullAXTree", ax));
    browser.set_redactor(protection(&known));
    let out = text(browser.snapshot(&policy(), false, None).await);
    assert!(!out.contains("synthetic"));
    assert!(out.contains("ref=e1"));
}

#[tokio::test]
async fn a_snapshot_from_a_replaced_document_publishes_neither_text_nor_new_refs() {
    let initial = shop_target();
    let h = initial.handle();
    let (mut browser, _) = tab(initial.on_fn("Accessibility.getFullAXTree", move |_| {
        h.push_event("DOM.documentUpdated", json!({}));
        Ok(ax_tree())
    }));
    assert!(matches!(
        browser.snapshot(&policy(), false, None).await,
        Err(ToolError::DiagnosticsUnavailable)
    ));
    assert!(browser.click(&policy(), "e1").await.is_err());
}

#[tokio::test]
async fn response_masks_nested_fields_and_known_values_and_preserves_public_fields() {
    let target=shop_target().on("Network.getResponseBody",json!({"body":r#"{"ok":true,"credentials":{"password":"sampleinput"},"nested":[{"email":"fixturebox"}],"message":"known\u002dmarker","token_count":7}"#,"base64Encoded":false}));
    let (mut browser, h) = tab(target);
    let known = SharedKnown::new();
    known.add(["known-marker"]);
    browser.set_redactor(protection(&known));
    let p = policy();
    text(browser.network(&p, None, false, 8).await);
    response(&h, "item", "application/json");
    response(&h, "known-marker", "text/plain");
    let list = text(browser.network(&p, None, false, 1).await);
    assert!(!list.contains("known-marker") && !list.contains("older requests"));
    let out = text(browser.network(&p, Some("item"), false, 8).await);
    assert!(out.contains("\"ok\":true") && out.contains("\"token_count\":7"));
    for hidden in [
        "sampleinput",
        "fixturebox",
        "known-marker",
        r"known\u002dmarker",
    ] {
        assert!(!out.contains(hidden));
    }
    assert!(matches!(
        browser.network(&p, Some("known-marker"), false, 1).await,
        Err(ToolError::DiagnosticsUnavailable)
    ));
}

#[tokio::test]
async fn temporary_masks_changed_during_body_read_discard_the_reply() {
    let known = SharedKnown::new();
    let during = known.clone();
    let target = shop_target().on_fn("Network.getResponseBody", move |_| {
        drop(during.scope("temporary-fixture"));
        Ok(json!({"base64Encoded":false,"body":"temporary-fixture"}))
    });
    let (mut browser, h) = tab(target);
    let p = policy();
    browser.set_redactor(protection(&known));
    text(browser.network(&p, None, false, 1).await);
    response(&h, "one", "text/plain");
    assert!(matches!(
        browser.network(&p, Some("one"), false, 1).await,
        Err(ToolError::DiagnosticsUnavailable)
    ));
}

#[tokio::test]
async fn response_format_and_inspection_budget_close_unverifiable_bodies() {
    let target = shop_target().on_fn("Network.getResponseBody", |p| {
        let body = match p["requestId"].as_str() {
            Some("html") => "<input value=\"fixture-content\">".into(),
            Some("bad") => "{ malformed fixture-content".into(),
            Some("form") => "account=fixture-content".into(),
            _ => "fixture-content".repeat(22_000),
        };
        Ok(json!({"body":body,"base64Encoded":false}))
    });
    let (mut browser, h) = tab(target);
    let p = policy();
    text(browser.network(&p, None, false, 1).await);
    for (id, mime) in [
        ("html", "text/html"),
        ("bad", "application/json"),
        ("form", "application/x-www-form-urlencoded"),
        ("large", "text/plain"),
    ] {
        response(&h, id, mime);
        let out = text(browser.network(&p, Some(id), false, 1).await);
        assert!(out.contains("body unavailable") && !out.contains("fixture-content"));
    }
}

#[tokio::test]
async fn snapshot_refs_are_limited_to_visible_complete_rows() {
    const BUTTONS: usize = 820;
    let ids: Vec<String> = (1..=BUTTONS).map(|n| n.to_string()).collect();
    let mut nodes = vec![json!({"nodeId":"root","role":{"value":"RootWebArea"},"childIds":ids})];
    for i in 1..=BUTTONS {
        nodes.push(
            json!({"nodeId":i.to_string(),"parentId":"root","backendDOMNodeId":i,
            "role":{"value":"button"},"name":{"value":format!("item {i} {}", "а<<<".repeat(24))}}),
        );
    }
    let (mut browser, h) =
        tab(shop_target().on("Accessibility.getFullAXTree", json!({"nodes":nodes})));
    let p = policy();
    let out = text(browser.snapshot(&p, false, None).await);
    assert!(
        out.len() <= navak_browser_tools::MAX_OUTPUT_BYTES,
        "complete response is {} bytes",
        out.len()
    );
    assert!(out.starts_with("<<<page-data:") && out.ends_with("<<<end page-data>>>"));
    assert!(out.contains("[truncated") && out.contains("[ref=e1]"));
    let last = out
        .lines()
        .filter_map(|line| line.rsplit_once(" [ref=e"))
        .filter_map(|(_, n)| n.strip_suffix(']')?.parse::<usize>().ok())
        .max()
        .expect("visible reference");
    assert!(last > 1 && last < BUTTONS);
    assert!(
        !out.contains(&format!("item {} ", last + 1)),
        "a partial next row was printed"
    );
    assert!(browser.hover(&p, &format!("e{}", last + 1)).await.is_err());
    assert!(input_calls(&h).is_empty());
    assert!(browser.hover(&p, &format!("e{last}")).await.is_ok());
}

#[test]
fn page_data_including_markers_and_truncation_obeys_the_requested_limit() {
    use navak_browser_tools::wrap_page_data;
    let raw = "<<<привет>>>".repeat(200);
    for limit in [0, 1, 20, 75, 76, 77, 80, 100, 1024, 2048] {
        let out = wrap_page_data(&raw, limit);
        assert!(out.len() <= limit, "limit {limit}, length {}", out.len());
        if !out.is_empty() {
            assert!(out.starts_with("<<<page-data:") && out.ends_with("<<<end page-data>>>"));
            assert_eq!(out.matches("<<<").count(), 2);
        }
    }
}

fn picked_button() -> Value {
    json!({"root":{"nodeId":1,"backendNodeId":1,"nodeType":1,"nodeName":"BUTTON","localName":"button",
         "attributes":["id","private-owner-label","title","request-label"],
         "children":[{"nodeId":2,"backendNodeId":2,"nodeType":3,"nodeName":"#text","nodeValue":"public greeting"}]}})
}

fn choose(h: &FakeHandle) {
    h.push_event("Overlay.inspectNodeRequested", json!({"backendNodeId":1}));
}

#[tokio::test]
async fn picked_fields_observe_owner_and_request_masks_before_clipping() -> Result<(), ToolError> {
    let known = SharedKnown::new();
    known.add(["private-owner-label"]);
    let extra = navak_redact::Redactor::new(
        Rules::empty(),
        navak_redact::KnownSecrets::from_values(["request-label"]),
        Lang::En,
    );
    let (mut browser, h) = tab(shop_target().on("DOM.getDocument", picked_button()));
    browser.set_redactor(protection(&known));
    h.client_redirect("https://reader:sample@shop.test/manual?private-query-marker=1#fragment");
    let policy = policy();
    browser.start_picker(&policy).await?;
    choose(&h);
    let data = browser
        .complete_pick(&policy, Some(&extra))
        .await?
        .expect("current selection");
    assert_eq!(data.url, "https://shop.test/manual");
    assert!(data.html.contains("public greeting"));
    let display = text(browser.picked(&policy).await);
    for value in [
        "private-owner-label",
        "request-label",
        "private-query-marker",
        "reader:sample",
        "#fragment",
    ] {
        assert!(!data.to_agent_text().contains(value) && !display.contains(value));
    }
    Ok(())
}

#[tokio::test]
async fn either_a_later_mask_or_replaced_rules_expire_the_cached_selection() -> Result<(), ToolError>
{
    let known = SharedKnown::new();
    let (mut browser, h) = tab(shop_target().on("DOM.getDocument", picked_button()));
    browser.set_redactor(protection(&known));
    let p = policy();
    browser.start_picker(&p).await?;
    choose(&h);
    assert!(browser.complete_pick(&p, None).await?.is_some());
    assert!(text(browser.picked(&p).await).contains("private-owner-label"));
    drop(known.scope("private-owner-label"));
    assert!(matches!(
        browser.picked(&p).await,
        Err(ToolError::NothingPicked)
    ));
    browser.start_picker(&p).await?;
    choose(&h);
    assert!(browser.complete_pick(&p, None).await?.is_some());
    browser.set_redactor(protection(&SharedKnown::new()));
    assert!(matches!(
        browser.picked(&p).await,
        Err(ToolError::NothingPicked)
    ));
    Ok(())
}

#[tokio::test]
async fn masks_changed_while_capturing_discard_the_unpublished_attachment() -> Result<(), ToolError>
{
    let known = SharedKnown::new();
    let during = known.clone();
    let (mut browser, h) = tab(shop_target().on_fn("DOM.getDocument", move |_| {
        drop(during.scope("private-owner-label"));
        Ok(picked_button())
    }));
    browser.set_redactor(protection(&known));
    let p = policy();
    browser.start_picker(&p).await?;
    choose(&h);
    assert!(matches!(
        browser.complete_pick(&p, None).await,
        Err(ToolError::NothingPicked)
    ));
    assert!(matches!(
        browser.picked(&p).await,
        Err(ToolError::NothingPicked)
    ));
    Ok(())
}

#[tokio::test]
async fn a_mask_spanning_rendered_css_fields_blocks_both_selection_outputs() -> Result<(), ToolError>
{
    for (pattern, value) in [
        ("color: fixture-cyan", "fixture-cyan"),
        ("color: ‹‹‹fixture", "<<<fixture"),
        ("fixture-cyan\n\n<<<end page-data>>>", "fixture-cyan"),
    ] {
        for use_owner_rule in [true, false] {
            let known = SharedKnown::new();
            let extra_known = SharedKnown::new();
            if use_owner_rule {
                known.add([pattern]);
            } else {
                extra_known.add([pattern]);
            }
            let extra = protection(&extra_known).get();
            let target = shop_target()
                .on("DOM.getDocument", picked_button())
                .on("CSS.getMatchedStylesForNode", json!({}))
                .on(
                    "CSS.getComputedStyleForNode",
                    json!({"computedStyle":[{"name":"color","value":value}]}),
                );
            let (mut browser, h) = tab(target);
            browser.set_redactor(protection(&known));
            let p = policy();
            browser.start_picker(&p).await?;
            choose(&h);
            assert!(matches!(
                browser.complete_pick(&p, Some(&extra)).await,
                Err(ToolError::NothingPicked)
            ));
            assert!(matches!(
                browser.picked(&p).await,
                Err(ToolError::NothingPicked)
            ));
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_accessibility_ref_expires_when_the_document_changes_at_the_same_address()
-> Result<(), ToolError> {
    let (mut browser, h) = tab(shop_target());
    let p = policy();
    text(browser.snapshot(&p, false, None).await);
    h.push_event("DOM.documentUpdated", json!({}));
    assert!(matches!(
        browser.hover(&p, "e1").await,
        Err(ToolError::StaleRef(_))
    ));
    assert!(input_calls(&h).is_empty());
    text(browser.snapshot(&p, false, None).await);
    assert!(browser.hover(&p, "e4").await.is_ok());
    Ok(())
}

#[tokio::test]
async fn an_unannounced_history_entry_change_expires_the_old_ref() -> Result<(), ToolError> {
    use std::sync::atomic::{AtomicI32, Ordering};
    let entry = Arc::new(AtomicI32::new(1));
    let current = Arc::clone(&entry);
    let target = shop_target().on_fn("Page.getNavigationHistory", move |_| {
        Ok(json!({"currentIndex":0,"entries":[{"id":current.load(Ordering::SeqCst),"url":SHOP}]}))
    });
    let (mut browser, h) = tab(target);
    let p = policy();
    text(browser.snapshot(&p, false, None).await);
    entry.store(2, Ordering::SeqCst);
    assert!(matches!(
        browser.type_text(&p, "e2", "public", false).await,
        Err(ToolError::StaleRef(_))
    ));
    assert!(!h.was_called("DOM.focus") && input_calls(&h).is_empty());
    Ok(())
}

#[tokio::test]
async fn a_document_change_during_geometry_lookup_prevents_pointer_input() -> Result<(), ToolError>
{
    let target = shop_target();
    let changed = target.handle();
    let target = target.on_fn("DOM.getBoxModel", move |_| {
        changed.push_event("DOM.documentUpdated", json!({}));
        Ok(json!({"model":{"content":[0,0,10,0,10,10,0,10]}}))
    });
    let (mut browser, h) = tab(target);
    let p = policy();
    text(browser.snapshot(&p, false, None).await);
    assert!(matches!(
        browser.click(&p, "e1").await,
        Err(ToolError::StaleRef(_))
    ));
    assert!(input_calls(&h).is_empty());
    Ok(())
}

#[tokio::test]
async fn screenshot_discards_a_capture_when_a_temporary_mask_changes() {
    for element in [None, Some("e1")] {
        for oversized in [false, true] {
            let known = SharedKnown::new();
            let during = known.clone();
            let mut first = true;
            let target = picture::target(0).on_fn("Page.captureScreenshot", move |params| {
                if std::mem::take(&mut first) {
                    drop(during.scope("synthetic-picture-label"));
                    if oversized {
                        return Ok(json!({"data": "A".repeat(navak_browser_tools::MAX_SCREENSHOT_BASE64 + 1)}));
                    }
                }
                picture::png(params)
            });
            let (mut browser, calls) = tab(target);
            let p = policy();
            browser.set_redactor(protection(&known));
            assert!(browser.snapshot(&p, false, None).await.is_ok());
            assert!(matches!(
                browser.screenshot(&p, element, None).await,
                Err(ToolError::ScreenshotChanged)
            ));
            assert_eq!(
                calls
                    .methods()
                    .iter()
                    .filter(|m| *m == "Page.captureScreenshot")
                    .count(),
                1
            );
            assert!(browser.screenshot(&p, element, None).await.is_ok());
        }
    }
}

#[tokio::test]
async fn viewport_screenshot_checks_changes_in_field_classification() {
    for (attribute, invalidates) in [
        (Some("autocomplete"), true),
        (Some("AuToCoMpLeTe"), true),
        (Some("  TyPe "), true),
        (Some(""), true),
        (Some(" "), true),
        (None, true),
        (Some("title"), false),
    ] {
        let target = picture::target(0);
        let events = target.handle();
        let target = target.on_fn("Page.captureScreenshot", move |params| {
            let event = match attribute {
                Some(name) => json!({"nodeId": 20, "name": name}),
                None => json!({"nodeId": 20}),
            };
            let mut modified = event.clone();
            modified["value"] = json!("fixture");
            events.push_event("DOM.attributeModified", modified);
            events.push_event("DOM.attributeRemoved", event);
            picture::png(params)
        });
        let (mut browser, _) = tab(target);
        let out = browser.screenshot(&policy(), None, None).await;
        if invalidates {
            assert!(matches!(out, Err(ToolError::ScreenshotChanged)));
        } else {
            assert!(matches!(out, Ok(ToolOutput::Image { .. })));
        }
    }
}
