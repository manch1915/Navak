//! Opt-in hidden WebView2 regression test, with a fresh synthetic store and profiles.
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use browser_proto::artifact_policy::{Kind, finish, load_installed_page, policy};
use resvg::tiny_skia::Pixmap;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    page::SIDE,
    request::{Operation, Theme},
    view,
};

fn fixture(root: &Path, kind: Kind, body: &str) -> Result<(String, String)> {
    let label = format!("{:x}", Sha256::digest(body.as_bytes()))[..32].to_owned();
    let host = format!("{label}.navak-artifact.invalid");
    let source = format!(
        "<!DOCTYPE html>\n<html><head><meta http-equiv=\"Content-Security-Policy\" content=\"{}\"><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">{body}",
        policy(&host, kind)
    );
    let dir = root.join("artifacts/library-v1/render").join(&label);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("index.html"), &source)?;
    Ok((label, format!("{:x}", Sha256::digest(source.as_bytes()))))
}

fn render(root: &Path, fixture: &(String, String), index: u16, theme: Theme) -> Result<Value> {
    let doc = load_installed_page(&fixture.0, &fixture.1, root, root)?;
    let profile = root.join(format!("profile-{}-{index}-{theme:?}", fixture.0));
    fs::create_dir(&profile)?;
    view::render(
        doc,
        Operation::Page { index, theme },
        &profile,
        Instant::now() + Duration::from_secs(30),
        None,
    )
    .with_context(|| format!("rendering slice {index} in {theme:?}"))
}

fn image(reply: Value, index: u16, more: bool) -> Result<Pixmap> {
    ensure!(
        reply["ok"] == true
            && reply["mime"] == "image/png"
            && reply["width"] == SIDE
            && reply["height"] == SIDE
            && reply["index"] == index
            && reply["more"] == more,
        "unexpected page metadata"
    );
    let bytes = STANDARD.decode(reply["base64"].as_str().context("missing page image")?)?;
    let pixels = Pixmap::decode_png(&bytes)?;
    ensure!(
        (pixels.width(), pixels.height()) == (SIDE, SIDE),
        "unexpected raster size"
    );
    Ok(pixels)
}

fn check(root: &Path) -> Result<()> {
    let html = fixture(
        root,
        Kind::Html,
        concat!(
            "\n<style>html{scroll-snap-type:y mandatory!important;scroll-behavior:smooth!important}",
            "body{margin:0}main,footer{scroll-snap-align:start}main{height:768px}",
            "@media(prefers-color-scheme:light){main{background:#217755}}",
            "@media(prefers-color-scheme:dark){main{background:#58304e}}",
            "section{height:768px;background:#3165bb}footer{height:137px;background:#aa3388}",
            "</style></head><body><main></main><section></section><footer></footer>",
            "<script>document.querySelector('main').style.background='red'</script></body></html>"
        ),
    )?;
    ensure!(
        load_installed_page(&html.0, &"0".repeat(64), root, root).is_err(),
        "unverified page"
    );
    let middle = image(render(root, &html, 1, Theme::System)?, 1, true)?;
    let last = image(render(root, &html, 2, Theme::System)?, 2, false)?;
    let row = |p: &Pixmap, y| {
        let pixel = p.pixel(30, y).unwrap();
        [pixel.red(), pixel.green(), pixel.blue(), pixel.alpha()]
    };
    ensure!(
        row(&middle, 0) == [0x31, 0x65, 0xbb, 255] && row(&middle, SIDE - 1) == row(&middle, 0),
        "unexpected colors between root snap positions: {:?}, {:?}",
        row(&middle, 0),
        row(&middle, SIDE - 1)
    );
    for (theme, expected) in [
        (Theme::Light, [0x21, 0x77, 0x55, 255]),
        (Theme::Dark, [0x58, 0x30, 0x4e, 255]),
    ] {
        let first = image(render(root, &html, 0, theme)?, 0, true)?;
        ensure!(
            row(&first, 0) == expected && row(&first, SIDE - 1) == expected,
            "unexpected first-page colors for {theme:?}: {:?}, {:?}",
            row(&first, 0),
            row(&first, SIDE - 1)
        );
    }
    ensure!(
        row(&last, 0) == [0xaa, 0x33, 0x88, 255]
            && row(&last, 136) == row(&last, 0)
            && row(&last, 137) == [0; 4],
        "unexpected last-page colors: {:?}, {:?}, {:?}",
        row(&last, 0),
        row(&last, 136),
        row(&last, 137)
    );
    let error = render(root, &html, 3, Theme::System)
        .err()
        .context("index beyond document was accepted")?;
    ensure!(
        format!("{error:#}").contains("outside document"),
        "unexpected error: {error:#}"
    );

    let style = root.join("artifact-lib");
    fs::create_dir(&style)?;
    fs::write(
        style.join("markdown.css"),
        include_bytes!("../../../../../assets/artifact-lib/markdown.css"),
    )?;
    let markdown = fixture(
        root,
        Kind::Markdown,
        concat!(
            "<link rel=\"stylesheet\" href=\"https://navak-lib.invalid/markdown.css\"></head><body class=\"markdown-body\">\n",
            "<h1>Field notes</h1><p>Offscreen document fixture.</p></body></html>\n"
        ),
    )?;
    let markdown_background = |theme| -> Result<u8> {
        let page = image(render(root, &markdown, 0, theme)?, 0, false)?;
        let background = page.pixels()[0];
        ensure!(
            page.pixels().iter().any(|p| *p != background),
            "blank Markdown page for {theme:?}"
        );
        Ok(background.red())
    };
    ensure!(
        markdown_background(Theme::Light)? > markdown_background(Theme::Dark)?,
        "expected a lighter Markdown canvas in the light theme"
    );
    Ok(())
}

#[test]
#[ignore = "needs the installed WebView2 runtime and a hidden compositor"]
fn hidden_webview_renders_distinct_html_pages_and_markdown() -> Result<()> {
    let root = browser_proto::temp_udf("document-pages")?;
    let result = check(&root);
    let cleanup = browser_proto::remove_udf(&root)
        .then_some(())
        .context("removing temporary fixtures");
    finish(result, cleanup)
}
