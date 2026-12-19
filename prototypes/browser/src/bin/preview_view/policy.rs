use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    BasicAuthenticationRequestedEventHandler, ClientCertificateRequestedEventHandler,
    DownloadStartingEventHandler, LaunchingExternalUriSchemeEventHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
    ServerCertificateErrorDetectedEventHandler, WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::System::Com::IStream;
use windows::core::{BOOL, Error, Interface, PWSTR, Result, w};

use super::wire::LocalOrigin;

mod owner_open;

#[derive(Default)]
pub struct HistoryMove {
    pub requested: Cell<bool>,
    pub rejected: Cell<bool>,
    pub reloading: Cell<bool>,
    pending: RefCell<HashSet<u64>>,
    document: RefCell<Option<DocumentRequest>>,
    saw_unsafe_document: Cell<bool>,
    committed_get: Cell<bool>,
    frame_ready: Cell<bool>,
    commit_pin: Cell<bool>,
    loading_documents: RefCell<HashSet<u64>>,
    frame_revision: Cell<u64>,
    pub(crate) owner_open: Rc<owner_open::OwnerOpen>,
    #[cfg(test)]
    pub(crate) observed_owner_completion: Cell<Option<(u64, bool, i32)>>,
}

struct DocumentRequest {
    id: u64,
    resource: String,
    get: bool,
    unsafe_method: bool,
}

/// Only the presented tab's STA may acquire this guard. NavigationStarting on that
/// STA leaves the event cancelled for as long as the engine owns the publication.
pub struct CommitPin<'a>(&'a HistoryMove);
impl Drop for CommitPin<'_> {
    fn drop(&mut self) {
        self.0.commit_pin.set(false);
    }
}

impl HistoryMove {
    pub fn pin(&self, document: std::num::NonZeroU64) -> Option<CommitPin<'_>> {
        if self.frame_revision() != Some(document)
            || !self.loading_documents.borrow().is_empty()
            || self.commit_pin.replace(true)
        {
            return None;
        }
        Some(CommitPin(self))
    }

    pub fn frame_revision(&self) -> Option<std::num::NonZeroU64> {
        let revision = self.frame_revision.get();
        if !self.frame_ready.get() || revision == u64::MAX {
            return None;
        }
        std::num::NonZeroU64::new(revision)
    }

    fn frame_changed(&self) {
        self.frame_revision
            .set(self.frame_revision.get().saturating_add(1));
    }
    fn active(&self) -> bool {
        self.requested.get() || self.reloading.get() || !self.pending.borrow().is_empty()
    }

    pub fn can_reload_get(&self) -> bool {
        !self.saw_unsafe_document.get() || self.committed_get.get()
    }

    fn observe_document(&self, url: &str, method: &str) {
        if method != "GET" {
            self.saw_unsafe_document.set(true);
            self.committed_get.set(false);
        }
        if let Some(request) = self.document.borrow_mut().as_mut()
            && request.resource == url.split('#').next().unwrap_or(url)
        {
            request.get |= method == "GET";
            request.unsafe_method |= method != "GET";
        }
    }
}

pub fn string(read: impl FnOnce(*mut PWSTR) -> Result<()>) -> Result<String> {
    let mut value = PWSTR::null();
    read(&mut value)?;
    Ok(take_pwstr(value))
}

fn required<T>(arg: Option<T>) -> Result<T> {
    arg.ok_or_else(|| Error::from_hresult(E_POINTER))
}

/// A failed event setter must also stop the view; returning a failed HRESULT alone
/// does not promise that WebView2 has cancelled its default action.
#[derive(Clone)]
struct Guard {
    controller: ICoreWebView2Controller,
    fault: Rc<Cell<bool>>,
}

impl Guard {
    fn apply(&self, handler: impl FnOnce() -> Result<()>) -> Result<()> {
        let result = handler();
        if result.is_err() {
            self.fault.set(true);
            // SAFETY: all policy callbacks execute on the controller's STA.
            unsafe { self.controller.Close()? };
        }
        result
    }
}

pub fn install(
    controller: &ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
    origin: Rc<LocalOrigin>,
    history_move: Rc<HistoryMove>,
) -> Result<Rc<Cell<bool>>> {
    let fault = Rc::new(Cell::new(false));
    let guard = Guard {
        controller: controller.clone(),
        fault: fault.clone(),
    };
    let mut token = 0;
    // SAFETY: register every handler while the child is hidden, before its first navigation.
    // Each closure only uses its own event's arguments on this STA.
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

        let make_nav_guard = |top_level| {
            let guard = guard.clone();
            let origin = origin.clone();
            let history_move = history_move.clone();
            NavigationStartingEventHandler::create(Box::new(move |_, args| {
                guard.apply(|| {
                    let args = required(args)?;
                    args.SetCancel(true)?;
                    if top_level && history_move.commit_pin.get() {
                        return Ok(());
                    }
                    let uri = string(|out| args.Uri(out))?;
                    let allowed = origin.allows(&uri);
                    if top_level {
                        history_move.frame_ready.set(false);
                        history_move.frame_changed();
                        let mut kind = COREWEBVIEW2_NAVIGATION_KIND::default();
                        args.cast::<ICoreWebView2NavigationStartingEventArgs3>()?
                            .NavigationKind(&mut kind)?;
                        let mut id = 0;
                        args.NavigationId(&mut id)?;
                        history_move.loading_documents.borrow_mut().insert(id);
                        *history_move.document.borrow_mut() = Some(DocumentRequest {
                            id,
                            resource: uri.split('#').next().unwrap_or(&uri).to_owned(),
                            get: false,
                            unsafe_method: false,
                        });
                        if kind == COREWEBVIEW2_NAVIGATION_KIND_BACK_OR_FORWARD {
                            history_move.pending.borrow_mut().insert(id);
                        }
                        if history_move.active() {
                            let mut has_body_type = BOOL::default();
                            args.RequestHeaders()?
                                .Contains(w!("Content-Type"), &mut has_body_type)?;
                            if has_body_type.as_bool() {
                                history_move.rejected.set(true);
                                history_move.owner_open.start(id, &uri, false)?;
                                return Ok(());
                            }
                        }
                        history_move.owner_open.start(id, &uri, allowed)?;
                    }
                    if allowed {
                        args.SetCancel(false)?;
                    }
                    Ok(())
                })
            }))
        };
        view.add_NavigationStarting(&make_nav_guard(true), &mut token)?;
        view.add_FrameNavigationStarting(&make_nav_guard(false), &mut token)?;
        history_move.owner_open.install(&view, &origin, &guard)?;
        let history = history_move.clone();
        view.add_SourceChanged(
            &webview2_com::SourceChangedEventHandler::create(Box::new(move |_, event| {
                history.frame_changed();
                let mut new_document = BOOL::default();
                if event.is_none_or(|event| {
                    event.IsNewDocument(&mut new_document).is_err() || new_document.as_bool()
                }) {
                    history.frame_ready.set(false);
                }
                Ok(())
            })),
            &mut token,
        )?;
        let history = history_move.clone();
        view.add_HistoryChanged(
            &webview2_com::HistoryChangedEventHandler::create(Box::new(move |_, _| {
                history.frame_changed();
                Ok(())
            })),
            &mut token,
        )?;
        let history = history_move.clone();
        let g = guard.clone();
        view.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                g.apply(|| {
                    let mut id = 0;
                    let args = required(args)?;
                    args.NavigationId(&mut id)?;
                    history.pending.borrow_mut().remove(&id);
                    history.loading_documents.borrow_mut().remove(&id);
                    let mut document = history.document.borrow_mut();
                    let latest = document.as_ref().is_some_and(|d| d.id == id);
                    if latest || history.owner_open.tracks(id) {
                        let mut success = BOOL::default();
                        args.IsSuccess(&mut success)?;
                        let mut http = 0;
                        let http_ok = args
                            .cast::<ICoreWebView2NavigationCompletedEventArgs2>()
                            .and_then(|args| args.HttpStatusCode(&mut http))
                            .is_ok()
                            && ((200..300).contains(&http) || http == 304);
                        #[cfg(test)]
                        if history.owner_open.tracks(id) {
                            history.observed_owner_completion.set(Some((
                                id,
                                success.as_bool(),
                                http,
                            )));
                        }
                        history
                            .owner_open
                            .completed(id, success.as_bool() && http_ok)?;
                        if latest {
                            history.frame_ready.set(success.as_bool() && http_ok);
                            let known_get =
                                document.take().is_some_and(|d| d.get && !d.unsafe_method);
                            history.committed_get.set(success.as_bool() && known_get);
                        }
                    }
                    Ok(())
                })
            })),
            &mut token,
        )?;
        let g = guard.clone();
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                g.apply(|| required(args)?.SetHandled(true))
            })),
            &mut token,
        )?;
        let g = guard.clone();
        view.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                g.apply(|| required(args)?.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY))
            })),
            &mut token,
        )?;
        let g = guard.clone();
        view.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                g.apply(|| {
                    let args = required(args)?;
                    args.SetCancel(true)?;
                    args.SetHandled(true)
                })
            })),
            &mut token,
        )?;
        let g = guard.clone();
        view.cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
                    g.apply(|| required(args)?.SetCancel(true))
                })),
                &mut token,
            )?;
        let g = guard.clone();
        view.cast::<ICoreWebView2_10>()?
            .add_BasicAuthenticationRequested(
                &BasicAuthenticationRequestedEventHandler::create(Box::new(move |_, args| {
                    g.apply(|| required(args)?.SetCancel(true))
                })),
                &mut token,
            )?;
        let g = guard.clone();
        view.cast::<ICoreWebView2_5>()?
            .add_ClientCertificateRequested(
                &ClientCertificateRequestedEventHandler::create(Box::new(move |_, args| {
                    g.apply(|| {
                        let args = required(args)?;
                        args.SetCancel(true)?;
                        args.SetHandled(true)
                    })
                })),
                &mut token,
            )?;
        let g = guard.clone();
        view.cast::<ICoreWebView2_14>()?
            .add_ServerCertificateErrorDetected(
                &ServerCertificateErrorDetectedEventHandler::create(Box::new(move |_, args| {
                    g.apply(|| {
                        required(args)?
                            .SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)
                    })
                })),
                &mut token,
            )?;
        view.cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                w!("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        let denied = environment.CreateWebResourceResponse(
            None::<&IStream>,
            403,
            w!("Forbidden"),
            w!("Cache-Control: no-store"),
        )?;
        view.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |view, args| {
                guard.apply(|| {
                    let args = required(args)?;
                    let request = args.Request()?;
                    let url = string(|out| request.Uri(out))?;
                    if !origin.allows(&url) {
                        args.SetResponse(&denied)?;
                    } else {
                        let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
                        args.ResourceContext(&mut context)?;
                        if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                            let method = string(|out| request.Method(out))?;
                            history_move.observe_document(&url, &method);
                            if history_move.active() && method != "GET" {
                                args.SetResponse(&denied)?;
                                history_move.rejected.set(true);
                                required(view)?.Stop()?;
                            } else if history_move.reloading.get() {
                                request
                                    .Headers()?
                                    .SetHeader(w!("Cache-Control"), w!("no-cache"))?;
                            }
                        }
                    }
                    Ok(())
                })
            })),
            &mut token,
        )?;
    }
    Ok(fault)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_idle_matching_document_can_hold_one_navigation_pin() {
        let h = HistoryMove::default();
        let revision = std::num::NonZeroU64::MIN;
        assert!(h.pin(revision).is_none());
        h.frame_changed();
        h.frame_ready.set(true);
        h.loading_documents.borrow_mut().insert(7);
        assert!(h.pin(revision).is_none());
        h.loading_documents.borrow_mut().remove(&7);
        assert!(h.pin(revision.checked_add(1).unwrap()).is_none());
        let pin = h.pin(revision).unwrap();
        assert!(h.commit_pin.get());
        assert!(h.pin(revision).is_none());
        drop(pin);
        assert!(!h.commit_pin.get());
        assert!(h.pin(revision).is_some());
    }

    #[test]
    fn capture_frame_document_never_reuses_a_revision_after_navigation_or_exhaustion() {
        let history = HistoryMove::default();
        assert!(history.frame_revision().is_none());
        history.frame_changed();
        history.frame_ready.set(true);
        let first = history.frame_revision().unwrap();
        history.frame_ready.set(false);
        history.frame_changed();
        assert!(history.frame_revision().is_none());
        history.frame_ready.set(true);
        assert_ne!(history.frame_revision().unwrap(), first);
        history.frame_revision.set(u64::MAX - 1);
        history.frame_changed();
        history.frame_changed();
        assert!(history.frame_revision().is_none());
    }
}
