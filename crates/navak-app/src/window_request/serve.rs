//! The window's side of "one window per installation": claiming the window,
//! listening for requests to show it, and carrying them out.
//!
//! The listener thread takes the request file itself, so the disk is never
//! touched on the interface thread; the interface only gets the parsed
//! request through a channel.

use std::path::PathBuf;
use std::time::Instant;

use gpui_kit::{AnyWindowHandle, App, AsyncApp, Context, Entity, WeakEntity, Window};
use navak_win::single_instance::{self, Acquired, ShowListener, WindowInstance};
use tokio::sync::mpsc;

use super::{
    APPLY_RETRY, Applied, Origin, Pending, RAISE_CHECK, RequestFile, WindowRequest, report_line,
    take,
};
use crate::new_session::view::StartNewSession;
use crate::window::MainWindow;

/// The outcome of [`claim`].
#[derive(Debug)]
pub enum Claim {
    /// This process is the window; keep the value until the window closes.
    First(SingleWindow),
    /// Another window of the same engine runs and was asked to show itself.
    AlreadyRunning,
    /// The claim could not be made; the reason. The window opens anyway:
    /// a second window is better than none.
    Failed(String),
}

/// The claim of the one window and its listener. Dropping it ends both.
#[derive(Debug)]
pub struct SingleWindow {
    requests: Option<mpsc::UnboundedReceiver<WindowRequest>>,
    file: Option<RequestFile>,
    // Field order is drop order: stop the listener before the claim ends.
    _listener: Option<ShowListener>,
    _instance: WindowInstance,
}

impl SingleWindow {
    /// The requests to show the window, for [`serve`]; `None` after the
    /// first call.
    pub fn take_requests(&mut self) -> Option<mpsc::UnboundedReceiver<WindowRequest>> {
        self.requests.take()
    }

    /// The request file of this window.
    pub fn request_file(&self) -> Option<RequestFile> {
        self.file.clone()
    }
}

/// Claims the window of `scope` (the engine's pipe name) or asks the running
/// one to show itself. `data_dir` is where the request file lives; without
/// it every request is `open`.
pub fn claim(scope: &str, data_dir: Option<PathBuf>) -> Claim {
    let file = data_dir.map(|dir| RequestFile::new(&dir, scope));
    let instance = match single_instance::acquire(scope) {
        Ok(Acquired::First(instance)) => instance,
        Ok(Acquired::AlreadyRunning) => return Claim::AlreadyRunning,
        Err(error) => return Claim::Failed(error.to_string()),
    };
    // Scripts that stand in for the tray icon read the file's name here: it
    // carries a key of the scope they cannot derive themselves.
    if let Some(name) = file.as_ref().and_then(|file| file.path().file_name()) {
        println!("WINDOW_REQUEST file {}", name.to_string_lossy());
    }
    let (sender, receiver) = mpsc::unbounded_channel();
    let own = file.clone();
    let listener = instance.listen(move || {
        let request = own.as_ref().map_or(WindowRequest::Open, take);
        // The window is gone when nobody receives; nothing to show then.
        let _ = sender.send(request);
    });
    let (listener, requests) = match listener {
        Ok(listener) => (Some(listener), Some(receiver)),
        Err(error) => {
            // The claim still stops second windows; they just cannot raise
            // this one.
            eprintln!("navak-app: cannot listen for requests to show the window: {error}");
            (None, None)
        }
    };
    Claim::First(SingleWindow {
        requests,
        file,
        _listener: listener,
        _instance: instance,
    })
}

/// The window requests are carried out in.
#[derive(Clone)]
struct Target {
    window: AnyWindowHandle,
    main: WeakEntity<MainWindow>,
}

impl Target {
    /// Runs `update` on the window's view; `Err` once the window is closed.
    fn update<R>(
        &self,
        cx: &mut AsyncApp,
        update: impl FnOnce(&mut MainWindow, &mut Window, &mut Context<MainWindow>) -> R,
    ) -> Result<R, ()> {
        let main = self.main.clone();
        self.window
            .update(cx, move |_, window, cx| {
                main.update(cx, |main, cx| update(main, window, cx))
            })
            .map_err(|_| ())?
            .map_err(|_| ())
    }
}

/// Carries out requests for the window `window` with the view `main`: first the request file
/// found at start, then every request to show the window. With
/// `focus_allowed` off (`--no-focus`) the window never takes the front.
pub fn serve(
    window: AnyWindowHandle,
    main: &Entity<MainWindow>,
    requests: Option<mpsc::UnboundedReceiver<WindowRequest>>,
    file: Option<RequestFile>,
    focus_allowed: bool,
    cx: &mut App,
) {
    let handle = Target {
        window,
        main: main.downgrade(),
    };
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let first = match file {
            Some(file) => executor.spawn(async move { take(&file) }).await,
            None => WindowRequest::Open,
        };
        let mut pending = Some(begin(&handle, Origin::Start, first, focus_allowed, cx));
        let mut requests = requests;
        loop {
            // A newer request replaces one still waiting for the list.
            let next = match (&mut requests, pending.is_some()) {
                (Some(receiver), true) => receiver.try_recv().ok(),
                (Some(receiver), false) => match receiver.recv().await {
                    Some(request) => Some(request),
                    None => return,
                },
                (None, true) => None,
                (None, false) => return,
            };
            if let Some(request) = next {
                pending = Some(begin(&handle, Origin::Show, request, focus_allowed, cx));
            }
            let Some(waiting) = &pending else {
                continue;
            };
            let applied = handle.update(cx, |main, window, cx| {
                apply(main, waiting.request(), window, cx)
            });
            let Ok(applied) = applied else {
                // The window is closed.
                return;
            };
            if waiting.retry(applied, Instant::now()) {
                executor.timer(APPLY_RETRY).await;
            } else {
                pending = None;
            }
        }
    })
    .detach();
}

/// Reports a request and, for a request to show, brings the window forward.
fn begin(
    handle: &Target,
    origin: Origin,
    request: WindowRequest,
    focus_allowed: bool,
    cx: &mut AsyncApp,
) -> Pending {
    println!("{}", report_line(origin, &request));
    if origin.raises(focus_allowed) {
        raise(handle, cx);
    }
    Pending::new(request, Instant::now())
}

/// Restores the window from the taskbar and asks for the front. Windows
/// gives the front only to a process that has the user's input or was
/// handed the right (the engine passes on the right its icon click gave it);
/// when it refuses, the taskbar button flashes instead.
fn raise(handle: &Target, cx: &mut AsyncApp) {
    // GPUI restores a minimised window and asks for the foreground.
    if handle
        .update(cx, |_, window, _| window.activate_window())
        .is_err()
    {
        return;
    }
    let timer = cx.background_executor().timer(RAISE_CHECK);
    let handle = handle.clone();
    cx.spawn(async move |cx| {
        timer.await;
        let _ = handle.update(cx, |_, window, _| {
            if !window.is_window_active() {
                window.request_attention();
            }
        });
    })
    .detach();
}

/// Shows what `request` names. A session needs the list: until it is in,
/// [`Applied::NotYet`]. A session that is not in the shown list is left
/// alone; the window is shown all the same.
fn apply(
    main: &mut MainWindow,
    request: &WindowRequest,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> Applied {
    let sidebar = main.sidebar().clone();
    match request {
        WindowRequest::Open => Applied::Done,
        WindowRequest::Session(id) => {
            if !sidebar.read(cx).is_loaded() {
                return Applied::NotYet;
            }
            sidebar.update(cx, |sidebar, cx| sidebar.pick_id(id.as_str(), window, cx));
            Applied::Done
        }
        // The agents first; the folders come from the list, so it waits
        // for the list.
        WindowRequest::NewSession => {
            if !sidebar.read(cx).is_loaded() {
                return Applied::NotYet;
            }
            main.start_new_session(&StartNewSession, window, cx);
            Applied::Done
        }
    }
}
