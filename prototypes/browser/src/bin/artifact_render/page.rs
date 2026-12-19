//! A fixed CSS-pixel slice of the prepared top-level document.
use std::sync::mpsc::channel;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use browser_proto::artifact_policy;
use resvg::tiny_skia::Pixmap;
use serde_json::{Value, json};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK, COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
    ICoreWebView2, ICoreWebView2_13,
};
use webview2_com::{CallDevToolsProtocolMethodCompletedHandler, ExecuteScriptCompletedHandler};
use windows::core::{HSTRING, Interface, PCWSTR, w};

use super::request::Theme;
use super::view::{pump, receive};

pub(super) const SIDE: u32 = 768;
const MAX_PNG: usize = (SIDE * SIDE * 4) as usize + 65_536;

fn command(view: &ICoreWebView2, method: PCWSTR, args: Value, deadline: Instant) -> Result<Value> {
    let (tx, rx) = channel();
    let completed =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, value| {
            let _ = tx.send(status.map(|()| value));
            Ok(())
        }));
    // SAFETY: all callers select private fixed operations on this STA's offline view.
    unsafe {
        view.CallDevToolsProtocolMethod(method, &HSTRING::from(args.to_string()), &completed)?
    };
    let reply = receive(&rx, deadline)??;
    ensure!(
        reply.len() <= MAX_PNG.div_ceil(3) * 4 + 1024,
        "oversized browser response"
    );
    let reply: Value = serde_json::from_str(&reply)?;
    ensure!(
        reply.is_object() && reply.get("error").is_none(),
        "browser refused page capture"
    );
    Ok(reply)
}

pub(super) fn configure(view: &ICoreWebView2, theme: Theme, deadline: Instant) -> Result<()> {
    // SAFETY: set before the first navigation, in addition to the response script-src policy.
    unsafe { view.Settings()?.SetIsScriptEnabled(false)? };
    let scheme = match theme {
        Theme::System => None,
        Theme::Light => Some(COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT),
        Theme::Dark => Some(COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK),
    };
    if let Some(scheme) = scheme {
        // SAFETY: this STA owns the view and its fresh, single-document profile.
        unsafe {
            view.cast::<ICoreWebView2_13>()?
                .Profile()?
                .SetPreferredColorScheme(scheme)?
        };
    }
    command(
        view,
        w!("Emulation.setDeviceMetricsOverride"),
        json!({
            "width": SIDE, "height": SIDE, "deviceScaleFactor": 1, "mobile": false
        }),
        deadline,
    )?;
    command(
        view,
        w!("Emulation.setScrollbarsHidden"),
        json!({"hidden":true}),
        deadline,
    )?;
    Ok(())
}

fn script(view: &ICoreWebView2, source: &str, deadline: Instant) -> Result<Value> {
    let (tx, rx) = channel();
    let completed = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
        let _ = tx.send(status.map(|()| result));
        Ok(())
    }));
    // SAFETY: only the fixed readiness and viewport operations below run as host scripts.
    unsafe { view.ExecuteScript(&HSTRING::from(source), &completed)? };
    let result = receive(&rx, deadline)??;
    ensure!(result.len() <= 512, "invalid document readback");
    Ok(serde_json::from_str(&result)?)
}

#[derive(Debug, PartialEq)]
struct Slice {
    top: u32,
    height: u32,
    scroll: u32,
    more: bool,
}

#[derive(Debug)]
pub(super) struct PageOutsideDocument;

impl std::fmt::Display for PageOutsideDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("page index outside document")
    }
}

impl std::error::Error for PageOutsideDocument {}

impl Slice {
    fn at(index: u16, extent: u32) -> Result<Self> {
        let top = u32::from(index) * SIDE;
        ensure!(top < extent, PageOutsideDocument);
        let height = SIDE.min(extent - top);
        Ok(Self {
            top,
            height,
            scroll: top.min(extent.saturating_sub(SIDE)),
            more: top + height < extent,
        })
    }
}

fn extent(metrics: &Value) -> Result<u32> {
    let height = metrics["cssContentSize"]["height"]
        .as_f64()
        .context("missing document height")?
        .ceil();
    ensure!(
        (1.0..=f64::from(i32::MAX)).contains(&height),
        "invalid document height"
    );
    let viewport = &metrics["cssVisualViewport"];
    ensure!(
        viewport["clientWidth"].as_f64() == Some(f64::from(SIDE))
            && viewport["clientHeight"].as_f64() == Some(f64::from(SIDE))
            && viewport["scale"].as_f64() == Some(1.0),
        "unexpected page viewport"
    );
    Ok(height as u32)
}

pub(super) fn capture(
    view: &ICoreWebView2,
    url: &str,
    index: u16,
    deadline: Instant,
) -> Result<Value> {
    loop {
        let ready = script(
            view,
            "document.readyState === 'complete' && document.fonts.status === 'loaded' ? document.URL : null",
            deadline,
        )?;
        if ready.as_str() == Some(url) {
            break;
        }
        pump(deadline)?;
    }
    // The stored document can snap the viewport to an author-defined landmark between
    // slices. Override only the root scroll settings in this disposable capture view.
    script(
        view,
        "document.scrollingElement.style.setProperty('scroll-snap-type','none','important');\
         document.scrollingElement.style.setProperty('scroll-behavior','auto','important');",
        deadline,
    )?;
    let metrics = || command(view, w!("Page.getLayoutMetrics"), json!({}), deadline);
    let page = Slice::at(index, extent(&metrics()?)?)?;
    // Only a host-computed integer is inserted. The browser clamps the last partial page.
    let scroll = format!(
        "window.scrollTo({{top:{},left:0,behavior:'instant'}}); window.scrollY",
        page.scroll
    );
    let actual = script(view, &scroll, deadline)?
        .as_f64()
        .context("missing scroll readback")?;
    ensure!(
        (actual - f64::from(page.scroll)).abs() < 1.0,
        "page scroll did not settle"
    );
    let layout = metrics()?;
    let viewport = &layout["cssVisualViewport"];
    ensure!(
        Slice::at(index, extent(&layout)?)? == page
            && viewport["pageX"].as_f64() == Some(0.0)
            && viewport["pageY"]
                .as_f64()
                .is_some_and(|y| (y - actual).abs() < 1.0),
        "browser viewport differs from requested page"
    );

    // Clip in absolute document coordinates. A compositor frame for the previous scroll
    // position must never be mistaken for this slice. The final clip excludes earlier rows.
    let screenshot = command(
        view,
        w!("Page.captureScreenshot"),
        json!({
            "format":"png", "fromSurface": true, "captureBeyondViewport": true,
            "clip": {"x":0, "y":page.top, "width":SIDE, "height":page.height, "scale":1}
        }),
        deadline,
    )?;
    ensure!(
        artifact_policy::url(view)? == url,
        "artifact navigation changed"
    );
    let data = screenshot["data"].as_str().context("missing screenshot")?;
    let encoded = page_image(data, page.height)?;
    Ok(
        json!({"ok":true, "mime":"image/png","width":SIDE,"height":SIDE,
        "index":index, "more":page.more, "base64":encoded}),
    )
}

fn page_image(data: &str, height: u32) -> Result<String> {
    ensure!(
        data.len() <= MAX_PNG.div_ceil(3) * 4,
        "oversized page capture"
    );
    let bytes = STANDARD.decode(data)?;
    ensure!(
        bytes.len() <= MAX_PNG
            && bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
            && bytes.get(16..20) == Some(SIDE.to_be_bytes().as_slice())
            && bytes.get(20..24) == Some(height.to_be_bytes().as_slice()),
        "wrong capture dimensions"
    );
    if height == SIDE {
        return Ok(data.to_owned());
    }
    let slice = Pixmap::decode_png(&bytes)?;
    let mut page = Pixmap::new(SIDE, SIDE).context("allocating last page")?;
    page.data_mut()[..slice.data().len()].copy_from_slice(slice.data());
    let bytes = page.encode_png()?;
    ensure!(bytes.len() <= MAX_PNG, "oversized final page");
    Ok(STANDARD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_boundaries_and_partial_last_pages_have_no_overlap() {
        assert_eq!(
            Slice::at(0, SIDE).unwrap(),
            Slice {
                top: 0,
                height: SIDE,
                scroll: 0,
                more: false
            }
        );
        assert!(Slice::at(1, SIDE).is_err());
        assert!(Slice::at(0, SIDE + 7).unwrap().more);
        assert_eq!(
            Slice::at(1, SIDE + 7).unwrap(),
            Slice {
                top: SIDE,
                height: 7,
                scroll: 7,
                more: false
            }
        );
        assert!(Slice::at(2, SIDE + 7).is_err());
        assert!(Slice::at(u16::MAX, SIDE).is_err());
    }

    #[test]
    fn final_page_preserves_first_row_and_pads_with_transparent_pixels() {
        let mut source = Pixmap::new(SIDE, 1).unwrap();
        source.fill(resvg::tiny_skia::Color::from_rgba8(3, 5, 7, 255));
        let encoded = STANDARD.encode(source.encode_png().unwrap());
        assert!(page_image(&encoded, SIDE).is_err());
        let padded = STANDARD.decode(page_image(&encoded, 1).unwrap()).unwrap();
        let page = Pixmap::decode_png(&padded).unwrap();
        assert_eq!((page.width(), page.height()), (SIDE, SIDE));
        assert_eq!(&page.data()[..4], &[3, 5, 7, 255]);
        assert!(
            page.data()[SIDE as usize * 4..]
                .iter()
                .all(|&byte| byte == 0)
        );
    }
}
