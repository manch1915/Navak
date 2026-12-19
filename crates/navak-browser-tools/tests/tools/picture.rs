//! Protocol samples for the normal screenshot entry point.
use super::{FakeTarget, SHOP, ToolError, ToolOutput, Value, json, policy, shop_target, tab};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageEncoder, codecs::png::PngEncoder};
use navak_browser_tools::CdpError;

pub(super) fn metrics(scroll: i32, width: i32, height: i32) -> Value {
    json!({"cssVisualViewport":{"pageX":0,"pageY":scroll,"clientWidth":width,
        "clientHeight":height,"scale":1,"zoom":1,"offsetX":0,"offsetY":0}})
}

fn observed() -> Value {
    json!({"root":{"nodeType":9,"nodeId":1,"nodeName":"#document","backendNodeId":1,
        "documentURL":SHOP,"childNodeCount":1,"children":[{"nodeType":1,"nodeId":2,
        "nodeName":"HTML","backendNodeId":2,"childNodeCount":3,"children":[
            {"nodeType":1,"nodeId":3,"nodeName":"BUTTON","backendNodeId":20},
            {"nodeType":1,"nodeId":4,"nodeName":"INPUT","backendNodeId":30},
            {"nodeType":1,"nodeId":5,"nodeName":"INPUT","backendNodeId":40}]}]}})
}

#[tokio::test]
async fn a_replaced_loader_at_the_same_history_entry_discards_its_capture() {
    let target = target(0);
    let calls = target.handle();
    let target=target.on_fn("Page.getFrameTree",move |_|{
        let loader=if calls.was_called("Page.captureScreenshot"){"replacement"}else{"initial"};
        Ok(json!({"frameTree":{"frame":{"id":"main","loaderId":loader,"url":SHOP,"mimeType":"text/html"}}}))
    });
    let (mut browser, calls) = tab(target);
    assert!(matches!(
        browser.screenshot(&policy(), None, None).await,
        Err(ToolError::ScreenshotChanged)
    ));
    assert!(calls.was_called("Page.captureScreenshot"));
}

fn layout(params: &Value, scroll: i32) -> Value {
    let mut strings = vec![
        SHOP,
        "main",
        "#document",
        "HTML",
        "BUTTON",
        "INPUT",
        "type",
        "password",
    ];
    let mut styles = Vec::new();
    let Some(names) = params["computedStyles"].as_array() else {
        panic!("computed style names")
    };
    for name in names {
        let value = match name.as_str().unwrap_or_default() {
            "font-size" => "16px",
            "writing-mode" => "horizontal-tb",
            "direction" => "ltr",
            "flex-direction" => "row",
            "order" => "0",
            "transition-duration" => "0s",
            "mix-blend-mode" => "normal",
            "border-image-outset" => "0",
            "-webkit-text-stroke-width" => "0px",
            "outline-width" => "3px",
            _ => "none",
        };
        styles.push(strings.len());
        strings.push(value);
    }
    let sparse = json!({"index":[],"value":[]});
    json!({"strings":strings,"documents":[{"documentURL":0,"frameId":1,
        "scrollOffsetX":0,"scrollOffsetY":scroll,"nodes":{"parentIndex":[-1,0,1,1,1],
        "nodeName":[2,3,4,5,5],"nodeType":[9,1,1,1,1],"nodeValue":[-1,-1,-1,-1,-1],
        "backendNodeId":[1,2,20,30,40],"attributes":[[],[],[],[],[6,7]],
        "inputValue":sparse,"textValue":sparse,"pseudoType":sparse,"contentDocumentIndex":sparse},
        "layout":{"nodeIndex":[0,1,2,3,4],"styles":[[],styles,styles,styles,styles],
        "bounds":[[0,0,2048,1400],[0,0,2048,1400],[98,198,44,24],[180,190,20,16],[240,190,20,16]],
        "text":[-1,-1,-1,-1,-1]},"textBoxes":{"layoutIndex":[],"bounds":[],"start":[],"length":[]}}]})
}

pub(super) fn target(scroll: i32) -> FakeTarget {
    shop_target()
        .on("Page.getLayoutMetrics", metrics(scroll, 800, 600))
        .on("DOM.getDocument", observed())
        .on(
            "Page.getFrameTree",
            json!({"frameTree":{"frame":{"id":"main","loaderId":"first","url":SHOP,"mimeType":"text/html"}}}),
        )
        .on_fn("DOMSnapshot.captureSnapshot", move |p| {
            Ok(layout(p, scroll))
        })
        .on_fn("Page.captureScreenshot", png)
}

pub(super) fn png(params: &Value) -> Result<Value, CdpError> {
    let clip = &params["clip"];
    let extent = |key: &str| {
        (clip[key].as_f64().unwrap_or_default() * clip["scale"].as_f64().unwrap_or_default())
            .round() as u32
    };
    let (width, height) = (extent("width"), extent("height"));
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(
            &vec![180; width as usize * height as usize],
            width,
            height,
            image::ExtendedColorType::L8,
        )
        .map_err(|e| CdpError::Transport(e.to_string()))?;
    Ok(json!({"data":STANDARD.encode(bytes)}))
}

pub(super) fn too_large(_: &Value) -> Result<Value, CdpError> {
    Ok(json!({"data":"A".repeat(32 * 1024 * 1024 + 1)}))
}

pub(super) fn assert_jpeg(output: Result<ToolOutput, ToolError>, width: u32, height: u32) {
    let Ok(ToolOutput::Image { mime, data }) = output else {
        panic!("expected verified image")
    };
    assert_eq!(mime, "image/jpeg");
    assert!(data.len() <= navak_browser_tools::MAX_SCREENSHOT_BASE64);
    let Ok(bytes) = STANDARD.decode(data) else {
        panic!("base64 JPEG")
    };
    let Ok(image) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg) else {
        panic!("JPEG pixels")
    };
    assert_eq!((image.width(), image.height()), (width, height));
}

#[tokio::test]
async fn a_small_selected_picture_is_covered_before_it_is_reduced() {
    for retry in [false, true] {
        let mut too_large_once = retry;
        let target = target(0)
            .on(
                "DOM.getBoxModel",
                json!({"model":{"border":[0,40,480,40,480,228,0,228]}}),
            )
            .on_fn("Page.captureScreenshot", move |p| {
                if std::mem::take(&mut too_large_once) {
                    too_large(p)
                } else {
                    png(p)
                }
            });
        let (mut browser, calls) = tab(target);
        let access = policy();
        assert!(browser.snapshot(&access, false, None).await.is_ok());
        let (width, height) = if retry { (120, 47) } else { (240, 94) };
        assert_jpeg(
            browser.screenshot(&access, Some("e1"), Some(240.0)).await,
            width,
            height,
        );
        let scales: Vec<_> = calls
            .calls()
            .into_iter()
            .filter(|(method, _)| method == "Page.captureScreenshot")
            .map(|(_, params)| params["clip"]["scale"].as_f64())
            .collect();
        if retry {
            assert_eq!(scales, [Some(1.0), Some(0.5)])
        } else {
            assert_eq!(scales, [Some(1.0)])
        }
    }
}

#[tokio::test]
async fn incomplete_layout_and_unknown_zoom_withhold_the_image() {
    for scenario in [
        "zoom",
        "missing-observed-node",
        "missing-geometry",
        "snapshot-limit",
        "active-child",
        "painted-outline",
    ] {
        let mut target = target(0);
        if scenario == "zoom" {
            let mut viewport = metrics(0, 800, 600);
            let Some(v) = viewport["cssVisualViewport"].as_object_mut() else {
                panic!("viewport")
            };
            v.remove("zoom");
            target = target.on("Page.getLayoutMetrics", viewport);
        } else {
            target = target.on_fn("DOMSnapshot.captureSnapshot", move |p| {
                let mut value = layout(p, 0);
                match scenario {
                    "missing-observed-node" => {
                        value["documents"][0]["nodes"]["backendNodeId"][4] = json!(999)
                    }
                    "missing-geometry" => {
                        value["documents"][0]["layout"]["bounds"][4] = json!([0, 0, 0, 0])
                    }
                    "snapshot-limit" => value["strings"] = json!(vec![""; 32_768]),
                    "active-child" => value["strings"][4] = json!("SCRIPT"),
                    "painted-outline" => {
                        let Some(position) = p["computedStyles"].as_array().and_then(|styles| {
                            styles.iter().position(|name| name == "outline-style")
                        }) else {
                            panic!("outline-style requested")
                        };
                        let Some(index) =
                            value["documents"][0]["layout"]["styles"][1][position].as_u64()
                        else {
                            panic!("style index")
                        };
                        value["strings"][index as usize] = json!("solid");
                    }
                    _ => unreachable!(),
                }
                Ok(value)
            });
        }
        let (mut browser, calls) = tab(target);
        assert!(
            matches!(
                browser.screenshot(&policy(), None, None).await,
                Err(ToolError::UnverifiableScreenshot)
            ),
            "{scenario}"
        );
        assert!(!calls.was_called("Page.captureScreenshot"), "{scenario}");
    }
}

#[tokio::test]
async fn both_redactors_cover_split_unicode_text_and_leave_public_pixels_readable() {
    use navak_redact::{Lang, LiveRedactor, Rules, SharedKnown};
    for regex in [false, true] {
        let known = SharedKnown::new();
        let registration = (!regex).then(|| known.scope("🟦label-1234"));
        let rules = if regex {
            let Ok(rules) = Rules::from_toml("[[rule]]\nid='fixture'\nregex='🟦label-[0-9]{4}'")
            else {
                panic!("fixture rule")
            };
            rules
        } else {
            Rules::empty()
        };
        let mut document = observed();
        let html = &mut document["root"]["children"][0];
        html["childNodeCount"] = json!(5);
        let Some(children) = html["children"].as_array_mut() else {
            panic!("children")
        };
        for (id, txt) in [(50, "🟦label"), (51, "-1234")] {
            children
                .push(json!({"nodeType":3,"nodeName":"#text","backendNodeId":id,"nodeValue":txt}));
        }
        let target=target(0).on("DOM.getDocument",document).on_fn("DOMSnapshot.captureSnapshot",|p| {
            let mut v=layout(p,0);
            let Some(strings)=v["strings"].as_array_mut() else {panic!("strings")};
            let base=strings.len();
            strings.extend([json!("#text"),json!("🟦label"),json!("-1234")]);
            let doc=&mut v["documents"][0];
            for (key, items) in [
                ("parentIndex",json!([1,1])),("nodeType",json!([3,3])),
                ("nodeName",json!([base,base])),("nodeValue",json!([base+1,base+2])),
                ("backendNodeId",json!([50,51])),("attributes",json!([[],[]]))
            ] {
                let (Some(values),Some(extra))=(doc["nodes"][key].as_array_mut(),items.as_array()) else {panic!("nodes")};
                values.extend_from_slice(extra);
            }
            let style=doc["layout"]["styles"][1].clone();
            for (key,items) in [
                ("nodeIndex",json!([5,6])),("bounds",json!([[-60,40,60,20],[0,40,75,20]])),
                ("styles",json!([style,style])),("text",json!([base+1,base+2]))
            ]{
                let (Some(values),Some(extra))=(doc["layout"][key].as_array_mut(),items.as_array()) else {panic!("layout")};
                values.extend_from_slice(extra);
            }
            doc["textBoxes"]=json!({"layoutIndex":[5,6],"bounds":[[-60,40,60,20],[0,40,75,20]],"start":[0,0],"length":[7,5]});
            Ok(v)
        });
        let (mut browser, _) = tab(target);
        browser.set_redactor(std::sync::Arc::new(LiveRedactor::new(
            rules,
            known,
            Lang::En,
        )));
        let Ok(ToolOutput::Image { data, .. }) =
            browser.screenshot(&policy(), None, Some(400.0)).await
        else {
            panic!("checked image")
        };
        let Ok(bytes) = STANDARD.decode(data) else {
            panic!("base64")
        };
        let Ok(decoded) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
        else {
            panic!("JPEG")
        };
        let img = decoded.to_luma8();
        assert!(img.get_pixel(15, 25)[0] < 8);
        assert!(img.get_pixel(130, 25)[0] > 175);
        drop(registration);
    }
}
