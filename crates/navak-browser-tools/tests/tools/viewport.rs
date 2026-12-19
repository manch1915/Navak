use super::*;
use navak_browser_tools::CdpError;

#[tokio::test]
async fn viewport_uses_fixed_sizes_and_restores_responsive_layout() -> Result<(), ToolError> {
    let (mut tab, handle) = tab(shop_target());
    let p = policy();
    for (preset, width, height) in [("phone", 375, 812), ("tablet", 768, 1024)] {
        call_tool(&mut tab, &p, "browser_viewport", &json!({"preset":preset})).await?;
        let calls = handle.calls();
        let settings: Vec<_> = calls
            .iter()
            .filter(|(m, _)| m.starts_with("Emulation."))
            .collect();
        let metrics = &settings[settings.len() - 2];
        assert_eq!(metrics.0, "Emulation.setDeviceMetricsOverride");
        assert_eq!(
            metrics.1,
            json!({"width":width,"height":height,"deviceScaleFactor":1,"mobile":true})
        );
        assert_eq!(
            settings.last().map(|entry| &entry.1),
            Some(&json!({"enabled":true}))
        );
    }
    call_tool(
        &mut tab,
        &p,
        "browser_viewport",
        &json!({"preset":"responsive"}),
    )
    .await?;
    let calls = handle.calls();
    assert!(
        calls
            .iter()
            .any(|(m, params)| m == "Emulation.clearDeviceMetricsOverride" && *params == json!({}))
    );
    assert!(
        calls
            .iter()
            .any(|(m, params)| m == "Emulation.setTouchEmulationEnabled"
                && *params == json!({"enabled":false}))
    );
    Ok(())
}

#[tokio::test]
async fn viewport_refuses_unknown_parameters_or_a_blocked_tab() {
    let (mut tab, handle) = tab(shop_target());
    let p = policy();
    for input in [
        json!({}),
        json!({"preset":"wide"}),
        json!({"preset":"phone","width":10000}),
    ] {
        assert!(matches!(
            call_tool(&mut tab, &p, "browser_viewport", &input).await,
            Err(ToolError::InvalidArgs(_))
        ));
    }
    let denied = SitePolicy::empty(Decision::Deny);
    assert!(matches!(
        call_tool(
            &mut tab,
            &denied,
            "browser_viewport",
            &json!({"preset":"phone"})
        )
        .await,
        Err(ToolError::SiteDenied { .. })
    ));
    assert!(!handle.methods().iter().any(|m| m.starts_with("Emulation.")));
}

#[tokio::test]
async fn failed_touch_setting_restores_the_preceding_viewport() -> Result<(), ToolError> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = AtomicUsize::new(0);
    let target = shop_target().on_fn("Emulation.setTouchEmulationEnabled", move |_| {
        if calls.fetch_add(1, Ordering::SeqCst) == 1 {
            Err(CdpError::Timeout)
        } else {
            Ok(json!({}))
        }
    });
    let (mut tab, handle) = tab(target);
    let p = policy();
    call_tool(&mut tab, &p, "browser_viewport", &json!({"preset":"phone"})).await?;
    let result = call_tool(
        &mut tab,
        &p,
        "browser_viewport",
        &json!({"preset":"tablet"}),
    )
    .await;
    assert!(matches!(
        result,
        Err(ToolError::Cdp {
            source: CdpError::Timeout,
            ..
        })
    ));
    let widths: Vec<_> = handle
        .calls()
        .into_iter()
        .filter(|(method, _)| method == "Emulation.setDeviceMetricsOverride")
        .filter_map(|(_, args)| args["width"].as_u64())
        .collect();
    assert_eq!(widths, [375, 768, 375]);
    // A later authorized request observes a fully restored viewport.
    assert!(tab.snapshot(&p, false, None).await.is_ok());
    Ok(())
}
