use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    ContentLoadingEventHandler, DOMContentLoadedEventHandler, SourceChangedEventHandler,
};
use windows::core::{BOOL, Interface, Result};

use super::{Guard, LocalOrigin, required, string};

mod state;
pub(crate) use state::OwnerOpen;

impl From<state::LostOwnerDocument> for windows::core::Error {
    fn from(_: state::LostOwnerDocument) -> Self {
        windows::Win32::Foundation::E_ABORT.into()
    }
}

impl OwnerOpen {
    pub(super) fn install(
        self: &Rc<Self>,
        view: &ICoreWebView2,
        origin: &Rc<LocalOrigin>,
        guard: &Guard,
    ) -> Result<()> {
        if !self.active() {
            return Ok(());
        }
        let watch = self.clone();
        let allowed = origin.clone();
        let g = guard.clone();
        let mut token = 0;
        // These are top-level CoreWebView2 events. Both expose the navigation ID.
        // Frame events have separate interfaces and are deliberately not subscribed.
        unsafe {
            view.add_ContentLoading(
                &ContentLoadingEventHandler::create(Box::new(move |view, args| {
                    if !watch.active() {
                        return Ok(());
                    }
                    g.apply(|| {
                        let event = required(args)?;
                        let mut id = 0;
                        event.NavigationId(&mut id)?;
                        if !watch.tracks(id) {
                            return Ok(());
                        }
                        let mut error = BOOL::default();
                        event.IsErrorPage(&mut error)?;
                        let view = required(view)?;
                        let source = string(|out| view.Source(out))?;
                        Ok(watch.content(
                            id,
                            &source,
                            !error.as_bool() && allowed.allows(&source),
                        )?)
                    })
                })),
                &mut token,
            )?;
            let watch = self.clone();
            let allowed = origin.clone();
            let g = guard.clone();
            view.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |view, event| {
                    if !watch.awaiting_source() {
                        return Ok(());
                    }
                    g.apply(|| {
                        let mut new_document = BOOL::default();
                        required(event)?.IsNewDocument(&mut new_document)?;
                        let view = required(view)?;
                        let source = string(|out| view.Source(out))?;
                        watch.source_changed(
                            new_document.as_bool(),
                            &source,
                            allowed.allows(&source),
                        );
                        Ok(())
                    })
                })),
                &mut token,
            )?;
            let watch = self.clone();
            let g = guard.clone();
            view.cast::<ICoreWebView2_2>()?.add_DOMContentLoaded(
                &DOMContentLoadedEventHandler::create(Box::new(move |view, args| {
                    if !watch.active() {
                        return Ok(());
                    }
                    g.apply(|| {
                        let mut id = 0;
                        required(args)?.NavigationId(&mut id)?;
                        if !watch.tracks(id) {
                            return Ok(());
                        }
                        let view = required(view)?;
                        let source = string(|out| view.Source(out))?;
                        watch.dom(id, &source);
                        Ok(())
                    })
                })),
                &mut token,
            )?;
        }
        Ok(())
    }
}
