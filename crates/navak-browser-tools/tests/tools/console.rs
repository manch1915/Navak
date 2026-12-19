use super::*;

pub(super) fn frame(loader: &str) -> Value {
    json!({"id":"FRAME","loaderId":loader,"url":SHOP,"securityOrigin":"https://shop.test","mimeType":"text/html"})
}

pub(super) fn target() -> FakeTarget {
    shop_target().on(
        "Page.getFrameTree",
        json!({"frameTree":{"frame":frame("LOADER")}}),
    )
}

pub(super) fn context(h: &FakeHandle, id: i64, frame: &str, default: bool, origin: &str) {
    h.push_event("Runtime.executionContextCreated",json!({"context":{"id":id,"origin":origin,"name":"",
        "uniqueId":format!("1000.1000.{id}"),"auxData":{"frameId":frame,"isDefault":default,"type":if default {"default"} else {"isolated"}}}}));
}

pub(super) fn log(h: &FakeHandle, id: i64, level: &str, args: Value) {
    h.push_event(
        "Runtime.consoleAPICalled",
        json!({"executionContextId":id,"timestamp":1234.0,"type":level,"args":args}),
    );
}

fn arg(s: &str) -> Value {
    json!({"type":"string","value":s})
}

#[tokio::test]
async fn only_the_confirmed_main_world_can_contribute_text_or_counts() {
    let (mut t, h) = tab(target());
    let p = policy();
    context(&h, 1, "FRAME", true, "https://shop.test");
    context(&h, 2, "CHILD", true, "https://shop.test");
    context(&h, 3, "FRAME", false, "https://shop.test");
    for id in [2, 3, 999] {
        log(&h, id, "error", json!([arg("foreign message")]))
    }
    h.push_event("Log.entryAdded",json!({"entry":{"source":"network","level":"error","text":"foreign diagnostic","timestamp":1234,"url":SHOP}}));
    h.push_event("Runtime.exceptionThrown",json!({"timestamp":1234,"exceptionDetails":{"executionContextId":2,"exceptionId":4,"text":"Uncaught","lineNumber":0,"columnNumber":2,"url":SHOP,"exception":{"type":"object","description":"private description"}}}));
    for source in ["https://mail.invalid/", "data:text/plain,hi", ""] {
        h.push_event("Runtime.consoleAPICalled",json!({"executionContextId":1,"timestamp":1234,"type":"log","args":[arg("foreign source")],
            "stackTrace":{"callFrames":[{"functionName":"f","scriptId":"7","url":source,"lineNumber":2,"columnNumber":1}]}}));
    }
    log(
        &h,
        1,
        "warning",
        json!([arg("Page ready"),{"type":"number","value":3},{"type":"boolean","value":true}]),
    );
    let result = call_tool(&mut t, &p, "browser_console", &json!({"limit":1})).await;
    let out = text(result);
    assert!(out.contains("[warning] Page ready 3 true"), "{out}");
    assert!(
        !out.contains("earlier messages") && !out.contains("foreign"),
        "{out}"
    );
    assert!(text(t.console(&p, "info", 10).await).contains("(no new messages)"));
}

#[tokio::test]
async fn credential_labels_urls_objects_and_split_arguments_never_reach_the_ring() {
    let (mut t, h) = tab(target());
    let p = policy();
    context(&h, 1, "FRAME", true, "https://shop.test");
    for args in [
        json!([arg("password:"), arg("canary secret")]),
        json!([arg("pass"), arg("word:"), arg("canary x")]),
        json!([arg("location /path?query=canary")]),
        json!([arg("https://user:canary@host.invalid/p?q=s#f")]),
        json!([{"type":"object","subtype":"node","className":"HTMLInputElement","objectId":"1.2.3","description":"input value=canary","preview":{"properties":[{"name":"value","value":"canary"}]}}]),
        json!([{"type":"object","value":{"password":"canary"}}]),
        json!([{"type":"function","description":"canary"}]),
        json!([
            arg(&format!("canary{}", "x".repeat(5500))),
            arg(&"x".repeat(5500))
        ]),
        json!([arg("normal result")]),
    ] {
        log(&h, 1, "log", args);
    }
    let out = text(t.console(&p, "info", 50).await);
    assert!(
        out.contains("normal result") && !out.contains("canary"),
        "{out}"
    );
}

#[tokio::test]
async fn silent_loader_or_history_change_discards_unread_messages_and_counts() {
    use std::sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    };
    let loader = Arc::new(AtomicI32::new(1));
    let entry = Arc::new(AtomicI32::new(1));
    let l = loader.clone();
    let e = entry.clone();
    let scripted = target()
        .on_fn("Page.getFrameTree", move |_| {
            Ok(json!({"frameTree":{"frame":frame(&l.load(Ordering::SeqCst).to_string())}}))
        })
        .on_fn("Page.getNavigationHistory", move |_| {
            Ok(json!({"currentIndex":0,"entries":[{"url":SHOP,"id":e.load(Ordering::SeqCst)}]}))
        });
    let (mut t, h) = tab(scripted);
    let p = policy();
    context(&h, 1, "FRAME", true, "https://shop.test");
    log(&h, 1, "log", json!([arg("control")]));
    assert!(text(t.console(&p, "info", 10).await).contains("control"));
    for changed in [&entry, &loader] {
        log(&h, 1, "log", json!([arg("stale message")]));
        text(t.network(&p, None, false, 10).await);
        log(&h, 1, "log", json!([arg("queued before the change")]));
        changed.fetch_add(1, Ordering::SeqCst);
        let out = text(t.console(&p, "info", 1).await);
        assert!(
            out.contains("(no new messages)") && !out.contains("earlier messages"),
            "{out}"
        );
    }
    log(&h, 1, "log", json!([arg("old context")]));
    context(&h, 2, "FRAME", true, "https://shop.test");
    log(&h, 2, "error", json!([arg("current")]));
    let out = text(t.console(&p, "info", 1).await);
    assert!(
        out.contains("[error] current") && !out.contains("earlier messages"),
        "{out}"
    );
}

#[tokio::test]
async fn current_policy_and_live_masks_invalidate_prepared_console_lines() {
    use navak_redact::{Lang, LiveRedactor, Rules, SharedKnown};
    use std::sync::Arc;
    let known = SharedKnown::new();
    let (mut t, h) = tab(target());
    let p = policy();
    t.set_console_redactor(Arc::new(LiveRedactor::new(
        Rules::builtin().expect("builtin rules"),
        known.clone(),
        Lang::En,
    )));
    context(&h, 1, "FRAME", true, "https://shop.test");
    log(&h, 1, "log", json!([arg("future private literal")]));
    t.pump_with_policy(&p)
        .await
        .expect("collect console events");
    assert!(known.add(["future private literal"]));
    assert!(text(t.console(&p, "info", 1).await).contains("(no new messages)"));
    log(
        &h,
        1,
        "log",
        json!([arg("future pri"), arg("vate literal")]),
    );
    let out = text(t.console(&p, "info", 1).await);
    assert!(out.contains("‹hidden›") && !out.contains("future"), "{out}");
    let temporary = known
        .scope("retired temporary value")
        .expect("temporary mask");
    assert!(text(t.console(&p, "info", 1).await).contains("(no new messages)"));
    log(&h, 1, "log", json!([arg("retired temporary value")]));
    drop(temporary);
    assert!(text(t.console(&p, "info", 1).await).contains("(no new messages)"));
    log(&h, 1, "log", json!([arg("before rules changed")]));
    text(t.network(&p, None, false, 10).await);
    t.set_console_redactor(Arc::new(LiveRedactor::new(
        Rules::builtin().expect("builtin rules"),
        known,
        Lang::En,
    )));
    assert!(text(t.console(&p, "info", 1).await).contains("(no new messages)"));
    log(&h, 1, "log", json!([arg("before policy changed")]));
    text(t.network(&p, None, false, 10).await);
    let mut newer = p.clone();
    newer.set(
        SitePattern::parse("script.test").expect("site"),
        Decision::Deny,
        Scope::Always,
    );
    assert!(text(t.console(&newer, "info", 1).await).contains("(no new messages)"));
}

#[tokio::test]
async fn console_ring_and_cursor() {
    let (mut t, h) = tab(target());
    let p = policy();
    context(&h, 1, "FRAME", true, "https://shop.test");
    for i in 0..205 {
        log(&h, 1, "log", json!([arg(&format!("line {i}"))]));
    }
    h.push_event("Runtime.exceptionThrown",json!({"timestamp":1234,"exceptionDetails":{"executionContextId":1,"exceptionId":4,"text":"Uncaught","lineNumber":0,"columnNumber":2,"url":SHOP,"exception":{"type":"object","subtype":"error","description":"private description"}}}));
    let out = text(t.console(&p, "info", 10).await);
    assert!(
        out.contains("[190 earlier messages not shown]")
            && out.contains("[error] Uncaught exception")
            && !out.contains("private description")
    );
    assert!(text(t.console(&p, "info", 10).await).contains("(no new messages)"));
    for (level, msg) in [("log", "noise"), ("warning", "slow")] {
        log(&h, 1, level, json!([arg(msg)]));
    }
    let out = text(t.console(&p, "warning", 10).await);
    assert!(out.contains("[warning] slow") && !out.contains("noise"));
}

#[tokio::test]
async fn long_lines_are_clipped() {
    let (mut t, h) = tab(target());
    let p = policy();
    context(&h, 1, "FRAME", true, "https://shop.test");
    log(&h, 1, "log", json!([arg(&"я".repeat(2000))]));
    let out = text(t.console(&p, "info", 1).await);
    assert!(
        out.contains(&format!("[info] {}…", "я".repeat(500))) && !out.contains(&"я".repeat(501))
    );
}

#[tokio::test]
async fn navigation_during_the_final_check_revokes_the_entire_console_answer() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let counter = Arc::new(AtomicUsize::new(0));
    let target = target();
    let events = target.handle();
    let signal = counter.clone();
    let scripted = target.on_fn("Page.getFrameTree", move |_| {
        if signal.load(Ordering::SeqCst) != 0 && signal.fetch_sub(1, Ordering::SeqCst) == 1 {
            events.push_event(
                "Page.frameNavigated",
                json!({"frame":frame("RELOADED"),"type":"Navigation"}),
            );
        }
        Ok(json!({"frameTree":{"frame":frame("LOADER")}}))
    });
    let (mut t, h) = tab(scripted);
    let p = policy();
    context(&h, 1, "FRAME", true, "https://shop.test");
    log(&h, 1, "log", json!([arg("initial")]));
    assert!(text(t.console(&p, "info", 10).await).contains("initial"));
    log(&h, 1, "log", json!([arg("queued before reload")]));
    counter.store(2, Ordering::SeqCst);
    let out = text(t.console(&p, "info", 1).await);
    assert!(
        out.contains("(no new messages)") && !out.contains("earlier messages"),
        "{out}"
    );
}

#[tokio::test]
async fn incomplete_bindings_context_reuse_and_unsupported_payloads_are_invisible() {
    for tree in [
        json!({}),
        json!({"frameTree":{"frame":{"id":"FRAME","url":SHOP,"securityOrigin":"https://shop.test"}}}),
        json!({"frameTree":{"frame":{"id":"FRAME","loaderId":"L","url":"https://shop.test/other","securityOrigin":"https://shop.test"}}}),
    ] {
        let (mut t, h) = tab(shop_target().on("Page.getFrameTree", tree));
        context(&h, 1, "FRAME", true, "https://shop.test");
        log(&h, 1, "error", json!([arg("not bound")]));
        assert!(text(t.console(&policy(), "info", 1).await).contains("(no new messages)"));
    }
    let (mut t, h) = tab(target());
    let p = policy();
    context(&h, 1, "FRAME", true, "https://shop.test");
    log(&h, 1, "log", json!([arg("before destruction")]));
    h.push_event(
        "Runtime.executionContextDestroyed",
        json!({"executionContextId":1,"executionContextUniqueId":"1000.1000.1"}),
    );
    context(&h, 1, "FRAME", true, "https://shop.test");
    log(&h, 1, "log", json!([arg("reused context")]));
    assert!(text(t.console(&p, "info", 1).await).contains("(no new messages)"));
    context(&h, 2, "FRAME", true, "https://shop.test");
    log(
        &h,
        2,
        "log",
        json!([{"type":"string","value":"discarded","description":"x".repeat(8200)}]),
    );
    log(
        &h,
        2,
        "log",
        json!([{"type":"number","value":12,"preview":{"properties":[{"name":"value","value":"discarded"}]}}]),
    );
    log(&h, 2, "dir", json!([arg("unsupported method")]));
    h.push_event("Runtime.consoleAPICalled",json!({"executionContextId":2,"type":"error","timestamp":1234,"context":"private#123","args":[arg("custom console")]}));
    assert!(text(t.console(&p, "info", 1).await).contains("(no new messages)"));
    log(&h, 2, "log", json!([arg("before revoke and restore")]));
    text(t.network(&p, None, false, 1).await);
    let mut changed = p.clone();
    let host = SitePattern::parse("shop.test").expect("site");
    changed.set(host.clone(), Decision::Deny, Scope::Always);
    changed.set(host, Decision::Allow, Scope::Always);
    assert!(text(t.console(&changed, "info", 1).await).contains("(no new messages)"));
}

#[tokio::test]
async fn a_new_main_world_survives_confirmation_of_its_fragment_url() {
    let mut next = frame("HASH");
    next["urlFragment"] = json!("#part");
    let root = next.clone();
    let (mut t, h) = tab(target()
        .on("Page.getFrameTree", json!({"frameTree":{"frame":root}}))
        .on(
            "Page.getNavigationHistory",
            json!({"currentIndex":0,"entries":[{"id":1,"url":format!("{SHOP}#part")}]}),
        ));
    let p = policy();
    h.push_event(
        "Page.frameNavigated",
        json!({"frame":next,"type":"Navigation"}),
    );
    context(&h, 99, "FRAME", true, "https://shop.test");
    assert!(text(t.console(&p, "info", 1).await).contains("(no new messages)"));
    log(&h, 99, "info", json!([arg("document with fragment")]));
    assert!(text(t.console(&p, "info", 1).await).contains("[info] document with fragment"));
}

#[tokio::test]
async fn console_rechecks_permission_before_restoring_a_cancelled_viewport() {
    use navak_browser_tools::{CdpEvent, CdpFuture, CdpTarget, ViewportPreset};
    use std::future::Future;
    use std::task::{Context, Waker};
    struct PausedTouch {
        target: FakeTarget,
        pause: bool,
    }
    impl CdpTarget for PausedTouch {
        fn call<'a>(&'a mut self, method: &'a str, p: Value) -> CdpFuture<'a, Value> {
            let reply = self.target.call(method, p);
            if method == "Emulation.setTouchEmulationEnabled" && std::mem::take(&mut self.pause) {
                return Box::pin(std::future::pending());
            }
            reply
        }
        fn next_event(&mut self, wait: Duration) -> CdpFuture<'_, Option<CdpEvent>> {
            self.target.next_event(wait)
        }
    }
    for allowed in [false, true] {
        let target = target();
        let h = target.handle();
        let mut t = BrowserTab::new(
            PausedTouch {
                target,
                pause: true,
            },
            TabContext {
                session: "synthetic".into(),
                autonomous: false,
            },
        )
        .with_timings(TabTimings {
            load: Duration::ZERO,
            settle: Duration::ZERO,
        });
        let p = policy();
        context(&h, 1, "FRAME", true, "https://shop.test");
        let mut change = Box::pin(t.viewport(&p, ViewportPreset::Phone));
        assert!(
            change
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        drop(change);
        log(&h, 1, "log", json!([arg("authorized detail")]));
        let policy = if allowed {
            p
        } else {
            SitePolicy::empty(Decision::Deny)
        };
        let result = t.console(&policy, "info", 5).await;
        assert_eq!(
            h.was_called("Emulation.clearDeviceMetricsOverride"),
            allowed
        );
        if allowed {
            assert!(text(result).contains("authorized detail"));
        } else {
            assert!(matches!(result, Err(ToolError::SiteDenied { .. })));
        }
    }
}
