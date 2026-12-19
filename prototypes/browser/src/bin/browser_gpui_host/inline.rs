//! Variant C creates the WebView2 controller on the same UI thread as the gpui window.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2EnvironmentOptions, ICoreWebView2NavigationCompletedEventArgs,
};
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{E_POINTER, HWND, RECT};
use windows::core::{Error, HSTRING, PCWSTR, PWSTR};

type Ready = Sender<Result<u32, String>>;
type Slot = Rc<RefCell<Option<ICoreWebView2Controller>>>;

pub(super) enum Command {
    Open {
        profile: PathBuf,
        url: String,
        bounds: RECT,
        ready: Ready,
    },
    Close(Sender<Result<(), String>>),
}

pub(super) struct Host {
    requests: Receiver<Command>,
    controller: Slot,
    window: HWND,
}

impl Host {
    pub(super) fn new(requests: Receiver<Command>, window: HWND) -> Self {
        Self {
            requests,
            controller: Rc::default(),
            window,
        }
    }

    pub(super) fn poll(&self) {
        while let Ok(request) = self.requests.try_recv() {
            match request {
                Command::Open {
                    profile,
                    url,
                    bounds,
                    ready,
                } => {
                    let callback = ready.clone();
                    if let Err(error) = open(
                        self.window,
                        bounds,
                        profile,
                        url,
                        self.controller.clone(),
                        callback,
                    ) {
                        let _ = ready.send(Err(error.to_string()));
                    }
                }
                Command::Close(done) => {
                    let controller = self.controller.borrow_mut().take();
                    // SAFETY: this is the apartment that owns the controller.
                    let result = controller.map_or(Ok(()), |c| unsafe { c.Close() });
                    let _ = done.send(result.map_err(|e| e.to_string()));
                }
            }
        }
    }
}

fn open(
    window: HWND,
    bounds: RECT,
    profile: PathBuf,
    url: String,
    slot: Slot,
    ready: Ready,
) -> windows::core::Result<()> {
    let options: ICoreWebView2EnvironmentOptions = CoreWebView2EnvironmentOptions::default().into();
    let profile = HSTRING::from(profile.as_os_str());
    let handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, env| {
            let result = status.and_then(|()| {
                let env = env.ok_or_else(|| Error::from_hresult(E_POINTER))?;
                let callback = ready.clone();
                let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                    move |status, controller| {
                        let result = status.and_then(|()| {
                            let controller =
                                controller.ok_or_else(|| Error::from_hresult(E_POINTER))?;
                            let callback = callback.clone();
                            let expected_url = url.clone();
                            let loaded = NavigationCompletedEventHandler::create(Box::new(
                                move |page, navigation| {
                                    match ready_page(&expected_url, page, navigation) {
                                        Ok(Some(pid)) => {
                                            let _ = callback.send(Ok(pid));
                                        }
                                        Ok(None) => {}
                                        Err(error) => {
                                            let _ = callback.send(Err(error.to_string()));
                                        }
                                    }
                                    Ok(())
                                },
                            ));
                            // SAFETY: all COM interfaces and their HWND belong to the gpui UI thread.
                            unsafe {
                                controller.SetBounds(bounds)?;
                                controller.SetIsVisible(true)?;
                                let page = controller.CoreWebView2()?;
                                let mut token = 0;
                                page.add_NavigationCompleted(&loaded, &mut token)?;
                                page.Navigate(&HSTRING::from(url.as_str()))?;
                            }
                            slot.replace(Some(controller));
                            Ok(())
                        });
                        if let Err(error) = result {
                            let _ = callback.send(Err(error.to_string()));
                        }
                        Ok(())
                    },
                ));
                // SAFETY: the parent window stays alive until the measurement ends.
                unsafe { env.CreateCoreWebView2Controller(window, &handler) }
            });
            if let Err(error) = result {
                let _ = ready.send(Err(error.to_string()));
            }
            Ok(())
        }));
    // SAFETY: WebView2 retains its completion callback after this initiation call.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &profile, &options, &handler)
    }
}

fn ready_page(
    expected_url: &str,
    page: Option<ICoreWebView2>,
    navigation: Option<ICoreWebView2NavigationCompletedEventArgs>,
) -> anyhow::Result<Option<u32>> {
    let (Some(page), Some(navigation)) = (page, navigation) else {
        anyhow::bail!("missing navigation result");
    };
    let mut source = PWSTR::null();
    let mut success = windows::core::BOOL(0);
    let mut pid = 0;
    // SAFETY: the page and navigation belong to the calling UI thread.
    unsafe { page.Source(&mut source)? };
    let url = take_pwstr(source);
    if url == "about:blank" {
        return Ok(None);
    }
    anyhow::ensure!(
        url == expected_url,
        "unexpected navigation in the prototype"
    );
    unsafe {
        navigation.IsSuccess(&mut success)?;
        page.BrowserProcessId(&mut pid)?;
    }
    anyhow::ensure!(success.as_bool() && pid != 0, "test page failed to load");
    Ok(Some(pid))
}
