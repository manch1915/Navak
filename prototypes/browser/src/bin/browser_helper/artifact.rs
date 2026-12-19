//! Narrow input and read-only state for a helper hosting one prepared artifact.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use browser_proto::artifact_policy::{Document, Events, Kind};
use serde_json::{Value, json};
use webview2_com::ExecuteScriptCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use windows::core::{BOOL, w};

pub(super) fn document(kind: &str, index: &str, library: &str) -> Result<Document> {
    let kind = match kind {
        "html" => Kind::Html,
        "markdown" => Kind::Markdown,
        "mermaid" => Kind::Mermaid,
        _ => bail!("unknown artifact kind"),
    };
    let index = Path::new(index);
    ensure!(
        index.file_name().and_then(|s| s.to_str()) == Some("index.html"),
        "expected index.html"
    );
    let label = index
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .context("missing render label")?;
    Document::load(label, kind, index, Path::new(library))
}

pub(super) use browser_proto::artifact_policy::{url, verify_profile};

pub(super) fn state(view: Option<&ICoreWebView2>, events: &Events, id: u64) -> Result<()> {
    let view = view.context("artifact tab closed")?;
    let mut messages = BOOL(1);
    let mut objects = BOOL(1);
    // SAFETY: query the dedicated view and its settings on the helper STA.
    unsafe {
        let settings = view.Settings()?;
        settings.IsWebMessageEnabled(&mut messages)?;
        settings.AreHostObjectsAllowed(&mut objects)?;
    }
    let mut reply = json!({"ev":"reply","id":id,"ok":true,"url":url(view)?,
        "documents":events.documents.get(),"assets":events.assets.get(),"forbidden":events.forbidden.get(),
        "navigation_denials":events.navigations_blocked.get(),"popup_denials":events.popups_blocked.get(),
        "host_objects":objects.as_bool(),"web_messages":messages.as_bool()});
    let done = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
        match status
            .map_err(anyhow::Error::from)
            .and_then(|()| Ok(serde_json::from_str::<Value>(&value)?))
        {
            Ok(dom) => reply["dom"] = dom,
            Err(error) => {
                reply["ok"] = false.into();
                reply["error"] = error.to_string().into();
            }
        }
        super::emit(reply);
        Ok(())
    }));
    // SAFETY: fixed observation, with no caller-supplied script.
    unsafe {
        view.ExecuteScript(w!("(() => { const s=document.querySelector('pre.mermaid > svg'); return { title:document.title.slice(0,128), diagram:s ? {width:s.viewBox.baseVal.width,height:s.viewBox.baseVal.height,nodes:s.querySelectorAll('g.node').length,edges:s.querySelectorAll('.flowchart-link').length,strict:globalThis.mermaid?.mermaidAPI.getSiteConfig().securityLevel} : null }; })()"), &done)?;
    }
    Ok(())
}
