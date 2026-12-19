//! A dedicated single-document viewer. The host supplies trusted file paths and
//! metadata; no request URL is translated into a filesystem path.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use anyhow::{Context, Result, ensure};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    DownloadStartingEventHandler, LaunchingExternalUriSchemeEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{E_OUTOFMEMORY, E_POINTER};
use windows::Win32::System::Com::IStream;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{BOOL, Error, HSTRING, Interface, PWSTR, Result as ComResult, w};

pub const OFFLINE_BROWSER_ARGS: &str = "--disable-background-networking --disable-component-update --disable-sync \
     --proxy-server=http://artifact-proxy.invalid:9 --host-resolver-rules=\"MAP * ~NOTFOUND\" \
     --force-webrtc-ip-handling-policy=disable_non_proxied_udp";

/// Surface cleanup failures even if the original operation also failed.
pub fn finish<T>(result: Result<T>, cleanup: Result<()>) -> Result<T> {
    match (result, cleanup) {
        (Err(error), Err(cleanup)) => Err(error.context(format!("cleanup failed: {cleanup:#}"))),
        (Ok(_), Err(cleanup)) => Err(cleanup),
        (result, Ok(())) => result,
    }
}

pub fn check_environment() -> Result<()> {
    ensure!(
        !std::env::vars_os().any(|(name, _)| name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("WEBVIEW2_")),
        "WebView2 environment overrides are unavailable in artifact mode"
    );
    Ok(())
}

pub fn verify_profile(env: &ICoreWebView2Environment, udf: &Path) -> Result<()> {
    let mut actual = PWSTR::null();
    // SAFETY: the environment lives in this STA, and take_pwstr releases its output string.
    unsafe {
        env.cast::<ICoreWebView2Environment7>()?
            .UserDataFolder(&mut actual)?;
    }
    ensure!(
        Path::new(&take_pwstr(actual))
            .canonicalize()
            .context("resolving WebView2 profile")?
            == udf.canonicalize().context("resolving allocated profile")?,
        "unexpected artifact UDF"
    );
    Ok(())
}

pub fn url(view: &ICoreWebView2) -> windows::core::Result<String> {
    let mut url = PWSTR::null();
    // SAFETY: Source allocates a COM string for the caller.
    unsafe {
        view.Source(&mut url)?;
    }
    Ok(take_pwstr(url))
}

mod prepared;
pub use prepared::{load_installed_diagram, load_installed_page};

const LIBRARY: &str = "https://navak-lib.invalid";

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Html,
    Markdown,
    Mermaid,
}

struct Asset {
    url: String,
    context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
    headers: HSTRING,
    bytes: Vec<u8>,
}

pub struct Document {
    pub url: String,
    kind: Kind,
    origin: String,
    page: Asset,
    assets: Vec<Asset>,
}

pub fn policy(host: &str, kind: Kind) -> String {
    let mut hosts = format!("https://{host}");
    if kind != Kind::Html {
        hosts.push(' ');
        hosts.push_str(LIBRARY);
    }
    format!(
        "default-src 'none'; script-src 'unsafe-inline' {hosts}; style-src 'unsafe-inline' {hosts}; \
        img-src data: blob: {hosts}; font-src data: {hosts}; media-src data: blob: {hosts}; \
        connect-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; \
        object-src 'none'; manifest-src 'none'; form-action 'none'; base-uri 'none'"
    )
}

impl Document {
    /// Number of installed styles and scripts expected for the prepared document kind.
    pub fn asset_count(&self) -> usize {
        self.assets.len()
    }

    /// Create exclusive offline options before the first controller opens.
    pub fn offline_options(
        &self,
        profile: &Path,
    ) -> Result<webview2_com::CoreWebView2EnvironmentOptions> {
        check_environment()?;
        // The loader reports its UDF before the first controller creates it.
        std::fs::create_dir(profile).context("creating fresh WebView2 profile")?;
        let options = webview2_com::CoreWebView2EnvironmentOptions::default();
        let mut args = OFFLINE_BROWSER_ARGS.to_owned();
        if self.kind == Kind::Mermaid {
            // Diagram layout needs SVG metrics. Software compositing avoids a hardware
            // GPU device for this static view; PNG is rasterized by the host.
            args.push_str(" --disable-gpu");
        }
        // SAFETY: these options have not been handed to the WebView2 loader.
        unsafe {
            options.set_exclusive_user_data_folder_access(true);
            options.set_additional_browser_arguments(args);
        }
        Ok(options)
    }

    /// Read only the owner's prepared index and the installed, kind-specific library.
    pub fn load(label: &str, kind: Kind, index: &Path, library: &Path) -> Result<Self> {
        Self::read(
            label,
            index,
            library,
            |path| Ok(std::fs::read(path)?),
            |_, _| Ok(kind),
        )
    }

    fn read(
        label: &str,
        index: &Path,
        library: &Path,
        read: impl Fn(&Path) -> Result<Vec<u8>>,
        select_kind: impl FnOnce(&str, &[u8]) -> Result<Kind>,
    ) -> Result<Self> {
        ensure!(
            label.len() == 32
                && label
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid artifact label"
        );
        let host = format!("{label}.navak-artifact.invalid");
        let bytes = read(index)?;
        let kind = select_kind(&host, &bytes)?;
        let origin = format!("https://{host}");
        let url = format!("{origin}/index.html");
        let headers = format!(
            "Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: {}; frame-ancestors 'none'\r\n\
             Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store",
            policy(&host, kind)
        );
        let page = Asset {
            url: url.clone(),
            context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
            headers: HSTRING::from(headers),
            bytes,
        };
        let styles = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET;
        let script = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT;
        let files: &[(&str, _, &str)] = match kind {
            Kind::Html => &[],
            Kind::Markdown => &[("markdown.css", styles, "text/css")],
            Kind::Mermaid => &[
                ("mermaid.css", styles, "text/css"),
                ("mermaid-init.mjs", script, "text/javascript"),
                ("mermaid.min.js", script, "text/javascript"),
            ],
        };
        let mut assets = Vec::new();
        for &(name, context, mime) in files {
            assets.push(Asset { url: format!("{LIBRARY}/{name}"), context,
                headers: HSTRING::from(format!("Content-Type: {mime}; charset=utf-8\r\nAccess-Control-Allow-Origin: {origin}\r\n\
                    Vary: Origin\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store")),
                bytes: read(&library.join(name))? });
        }
        Ok(Self {
            url,
            kind,
            origin,
            page,
            assets,
        })
    }
}

#[derive(Default)]
pub struct Events {
    pub mermaid_url: Option<String>,
    pub exporting: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub documents: Cell<u32>,
    pub assets: Cell<u32>,
    pub forbidden: Cell<u32>,
    pub navigations_blocked: Cell<u32>,
    pub popups_blocked: Cell<u32>,
}

fn required<T>(arg: Option<T>) -> ComResult<T> {
    arg.ok_or_else(|| Error::from_hresult(E_POINTER))
}

fn close_on_error<T>(controller: &ICoreWebView2Controller, result: ComResult<T>) -> ComResult<T> {
    if result.is_err() {
        // SAFETY: every event runs in the STA that owns the controller.
        unsafe {
            controller.Close()?;
        }
    }
    result
}

fn string(get: impl FnOnce(*mut PWSTR) -> ComResult<()>) -> ComResult<String> {
    let mut value = PWSTR::null();
    get(&mut value)?;
    Ok(take_pwstr(value))
}

impl Document {
    fn select(
        &self,
        view: &ICoreWebView2,
        event: &ICoreWebView2WebResourceRequestedEventArgs,
        admitted: bool,
        document_served: bool,
    ) -> ComResult<Option<&Asset>> {
        // SAFETY: getters on event-owned interfaces in the calling STA.
        unsafe {
            let mut source = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_NONE;
            event
                .cast::<ICoreWebView2WebResourceRequestedEventArgs2>()?
                .RequestedSourceKind(&mut source)?;
            let req = event.Request()?;
            if !admitted
                || source != COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT
                || string(|out| req.Method(out))? != "GET"
            {
                return Ok(None);
            }
            let uri = string(|out| req.Uri(out))?;
            let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
            event.ResourceContext(&mut context)?;
            if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                return Ok((!document_served && uri == self.url).then_some(&self.page));
            }
            let Some(asset) = self
                .assets
                .iter()
                .find(|item| item.context == context && item.url == uri)
            else {
                return Ok(None);
            };
            if !document_served || string(|out| view.Source(out))? != self.url {
                return Ok(None);
            }
            let headers = req.Headers()?;
            let mut has_origin = BOOL(0);
            headers.Contains(w!("Origin"), &mut has_origin)?;
            if has_origin.as_bool() {
                if string(|out| headers.GetHeader(w!("Origin"), out))? != self.origin {
                    return Ok(None);
                }
            } else if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT {
                // Both the module and its classic dependency use CORS.
                return Ok(None);
            }
            Ok(Some(asset))
        }
    }
}

/// Install before the controller's first navigation, in a dedicated environment.
/// Folder mappings bypass WebResourceRequested in WebView2. Leave both reserved
/// HTTPS names unmapped so every response passes the in-memory allowlist.
pub fn install(
    controller: &ICoreWebView2Controller,
    env: &ICoreWebView2Environment,
    document: Document,
) -> Result<Rc<Events>> {
    let events = Rc::new(Events {
        mermaid_url: (document.kind == Kind::Mermaid).then(|| document.url.clone()),
        ..Events::default()
    });
    let admitted = Rc::new(Cell::new(false));
    let url = document.url.clone();
    let mut token = 0;
    // SAFETY: the caller owns the environment, controller, HWND and STA. All
    // handlers run here. No page is loaded until every registration succeeds.
    unsafe {
        let view = controller.CoreWebView2()?;
        let settings = view.Settings()?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        settings
            .cast::<ICoreWebView2Settings3>()?
            .SetAreBrowserAcceleratorKeysEnabled(false)?;
        let autofill = settings.cast::<ICoreWebView2Settings4>()?;
        autofill.SetIsPasswordAutosaveEnabled(false)?;
        autofill.SetIsGeneralAutofillEnabled(false)?;
        controller
            .cast::<ICoreWebView2Controller4>()?
            .SetAllowExternalDrop(false)?;
        let allow = admitted.clone();
        let counts = events.clone();
        let stop = controller.clone();
        view.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let args = close_on_error(&stop, required(args))?;
                close_on_error(&stop, args.SetCancel(true))?;
                if !allow.get() && string(|out| args.Uri(out))? == url {
                    allow.set(true);
                    close_on_error(&stop, args.SetCancel(false))?;
                } else {
                    counts
                        .navigations_blocked
                        .set(counts.navigations_blocked.get() + 1);
                }
                Ok(())
            })),
            &mut token,
        )?;
        let stop = controller.clone();
        view.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                close_on_error(
                    &stop,
                    required(args).and_then(|event| event.SetCancel(true)),
                )
            })),
            &mut token,
        )?;
        let counts = events.clone();
        let stop = controller.clone();
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                close_on_error(
                    &stop,
                    required(args).and_then(|event| event.SetHandled(true)),
                )?;
                counts.popups_blocked.set(counts.popups_blocked.get() + 1);
                Ok(())
            })),
            &mut token,
        )?;
        let stop = controller.clone();
        view.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                close_on_error(
                    &stop,
                    required(args)
                        .and_then(|event| event.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)),
                )
            })),
            &mut token,
        )?;
        let stop = controller.clone();
        view.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                close_on_error(
                    &stop,
                    required(args).and_then(|args| {
                        args.SetCancel(true)?;
                        args.SetHandled(true)
                    }),
                )
            })),
            &mut token,
        )?;
        let stop = controller.clone();
        view.cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
                    close_on_error(
                        &stop,
                        required(args).and_then(|event| event.SetCancel(true)),
                    )
                })),
                &mut token,
            )?;
        view.cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                w!("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        let denied = env.CreateWebResourceResponse(None::<&IStream>, 403, w!("Forbidden"),
            w!("Content-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff"))?;
        let counts = events.clone();
        let env = env.clone();
        let stop = controller.clone();
        view.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |view, args| {
                let args = match args {
                    Some(args) => args,
                    None => {
                        stop.Close()?;
                        return Ok(());
                    }
                };
                if let Err(error) = args.SetResponse(&denied) {
                    stop.Close()?;
                    return Err(error);
                }
                let asset = document.select(
                    &required(view)?,
                    &args,
                    admitted.get(),
                    counts.documents.get() != 0,
                )?;
                let Some(asset) = asset else {
                    counts.forbidden.set(counts.forbidden.get() + 1);
                    return Ok(());
                };
                let stream = SHCreateMemStream(Some(&asset.bytes))
                    .ok_or_else(|| Error::from_hresult(E_OUTOFMEMORY))?;
                let response =
                    env.CreateWebResourceResponse(&stream, 200, w!("OK"), &asset.headers)?;
                args.SetResponse(&response)?;
                let count = if asset.context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                    &counts.documents
                } else {
                    &counts.assets
                };
                count.set(count.get() + 1);
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(events)
}
