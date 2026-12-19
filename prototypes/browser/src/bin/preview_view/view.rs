use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    BrowserProcessExitedEventHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler, ProcessFailedEventHandler,
    SourceChangedEventHandler,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::IStream;
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetParent, GetWindowRect, IsIconic, IsWindowVisible, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow,
};
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, w};

use super::{
    Control, LocalOrigin, OwnerAction, Profile, Refused, Reply, policy, pump, verify_udf,
    viewport::Viewport, wait, wire,
};

mod capture;
#[path = "../../../../../crates/navak-win/src/webview_policy/close.rs"]
mod close;
mod history;
mod navigation;
mod picker;
#[cfg(test)]
mod profile_cookie_test;
mod tabs;

fn named_controller_options(
    environment: &ICoreWebView2Environment10,
    profile: Profile,
) -> windows::core::Result<ICoreWebView2ControllerOptions> {
    // SAFETY: the options are configured on the environment's STA before controller creation.
    unsafe {
        let options = environment.CreateCoreWebView2ControllerOptions()?;
        options.SetProfileName(&HSTRING::from(profile.name()))?;
        options.SetIsInPrivateModeEnabled(matches!(profile, Profile::PrivateAgent))?;
        Ok(options)
    }
}

pub fn open(
    host: HWND,
    udf: PathBuf,
    profile: Profile,
    origin: LocalOrigin,
    control: &mut Control,
) -> Result<crate::opening::Exit> {
    let deadline = Instant::now() + Duration::from_secs(15);
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: the environment options have not yet been handed to the loader.
    unsafe {
        options.set_exclusive_user_data_folder_access(true);
        options.set_are_browser_extensions_enabled(false);
        options.set_additional_browser_arguments(origin.network_options());
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let (tx, rx) = channel();
    let created =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, env| {
            let _ = tx.send(status.map(|()| env));
            Ok(())
        }));
    // SAFETY: live options and callback, one STA, fixed trusted UDF.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(udf.as_os_str()),
            &options,
            &created,
        )?
    };
    let env = wait(&rx, deadline, || control.poll())??.context("no environment")?;
    browser_proto::artifact_policy::verify_profile(&env, &udf)?;
    let (exited_tx, exited_rx) = channel();
    let mut token = 0;
    // SAFETY: register before an operation can start the single browser process.
    unsafe {
        env.cast::<ICoreWebView2Environment5>()?
            .add_BrowserProcessExited(
                &BrowserProcessExitedEventHandler::create(Box::new(move |_, _| {
                    let _ = exited_tx.send(());
                    Ok(())
                })),
                &mut token,
            )?;
    }
    let project = tabs::Project {
        host,
        env: &env,
        profile,
        udf: &udf,
        origin: Rc::new(origin),
    };
    let mut opening = crate::opening::OpenReply::Pending;
    let result = tabs::run(project, control, deadline, &mut opening);
    let closed_at = Instant::now();
    opening.finish(
        result,
        wire::emit,
        || wait_for_browser_exit(&exited_rx, closed_at),
        || close_requested_after_refusal(&control.input, closed_at + close::CLOSE_GRACE),
    )
}

fn close_requested_after_refusal(
    input: &Receiver<Result<wire::Request, ()>>,
    deadline: Instant,
) -> bool {
    matches!(
        wait(input, deadline, || Ok(())),
        Ok(Ok(wire::Request::Close {}))
    )
}

fn wait_for_browser_exit(events: &Receiver<()>, closed_at: Instant) -> Result<()> {
    wait(events, closed_at + close::CLOSE_GRACE, || Ok(()))
        .map_err(|_| Refused("browser_exit").into())
}

struct Session<'a> {
    host: HWND,
    controller: tabs::Controller,
    env: &'a ICoreWebView2Environment,
    profile: Profile,
    udf: &'a Path,
    origin: Rc<LocalOrigin>,
    history_move: Rc<policy::HistoryMove>,
}

struct Presentation {
    controller: ICoreWebView2Controller,
    view: ICoreWebView2_19,
    visible: Option<bool>,
    screen_origin: Option<(i32, i32)>,
}

impl Presentation {
    fn new(controller: &ICoreWebView2Controller, view: &ICoreWebView2) -> Result<Self> {
        Ok(Self {
            controller: controller.clone(),
            view: view.cast()?,
            visible: None,
            screen_origin: None,
        })
    }

    fn sync(&mut self, host: HWND) -> Result<()> {
        let visible = Self::host_visible(host);
        self.set_visible(visible)?;
        if visible {
            // Moving the desktop window leaves the child bounds unchanged. WebView2
            // needs the new screen origin to place its own input and accessibility UI.
            let mut bounds = RECT::default();
            unsafe { GetWindowRect(host, &mut bounds)? };
            let origin = (bounds.left, bounds.top);
            if self.screen_origin != Some(origin) {
                unsafe { self.controller.NotifyParentWindowPositionChanged()? };
                self.screen_origin = Some(origin);
            }
        }
        Ok(())
    }

    fn host_visible(host: HWND) -> bool {
        // IsWindowVisible includes hidden ancestors. A minimized top-level window can still
        // have WS_VISIBLE. A visible page may be reading or playing media without any input.
        // SAFETY: these are read-only queries on the controller's live host and its ancestor.
        unsafe {
            let root = GetAncestor(host, GA_ROOT);
            !root.is_invalid() && IsWindowVisible(host).as_bool() && !IsIconic(root).as_bool()
        }
    }

    fn set_visible(&mut self, visible: bool) -> Result<()> {
        if self.visible == Some(visible) {
            return Ok(());
        }
        self.visible = None;
        // SAFETY: both interfaces belong to the same live view on its STA.
        unsafe {
            self.controller.SetIsVisible(visible)?;
            self.view.SetMemoryUsageTargetLevel(if visible {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            })?;
        }
        self.visible = Some(visible);
        Ok(())
    }
}

impl Session<'_> {
    fn wait_for_owner_document(
        &self,
        view: &ICoreWebView2,
        changed: &Receiver<()>,
        deadline: Instant,
        mut poll: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let owner = &self.history_move.owner_open;
        loop {
            poll()?;
            ensure!(Instant::now() < deadline, Refused("timeout"));
            let source = browser_proto::artifact_policy::url(view)?;
            ensure!(!owner.refused(), Refused("navigation"));
            if owner.ready(&source) {
                return poll();
            }
            if owner.awaiting_source() {
                ensure!(self.origin.allows(&source), Refused("origin"));
            }
            wait(changed, deadline, &mut poll)?;
        }
    }

    fn verify_profile(&self, view: &ICoreWebView2) -> Result<()> {
        browser_proto::artifact_policy::verify_profile(self.env, self.udf)?;
        // SAFETY: read the actual controller profile and its persistence from the live view.
        unsafe {
            let profile = view.cast::<ICoreWebView2_13>()?.Profile()?;
            let mut private = BOOL::default();
            profile.IsInPrivateModeEnabled(&mut private)?;
            ensure!(
                private.as_bool() == matches!(self.profile, Profile::PrivateAgent)
                    && policy::string(|out| profile.ProfileName(out))? == self.profile.name(),
                Refused("profile")
            );
        }
        Ok(())
    }

    fn layout(&self, control: &mut Control, ready: bool) -> Result<()> {
        let [x, y, w, h] = control.rect;
        let visible = ready && control.visible && w > 0 && h > 0;
        // SAFETY: the host was created on this STA and must still belong to the authenticated parent.
        unsafe {
            ensure!(GetParent(self.host)? == control.parent, Refused("parent"));
            if !visible {
                let _ = ShowWindow(self.host, SW_HIDE);
            }
            SetWindowPos(self.host, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE)?;
            self.controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            })?;
            if visible {
                let _ = ShowWindow(self.host, SW_SHOWNOACTIVATE);
            }
        }
        control.dirty = false;
        Ok(())
    }

    fn navigate_get(
        &self,
        view: &ICoreWebView2,
        url: &str,
        deadline: Instant,
        poll: impl FnMut() -> Result<()>,
    ) -> Result<String> {
        self.load_document(view, url, false, deadline, poll)
    }

    fn request_get(&self, view: &ICoreWebView2, url: &str) -> Result<()> {
        ensure!(self.origin.allows(url), Refused("origin"));
        // SAFETY: create a fresh, bodyless GET on the controller's own STA.
        unsafe {
            let request = self
                .env
                .cast::<ICoreWebView2Environment2>()?
                .CreateWebResourceRequest(
                    &HSTRING::from(url),
                    w!("GET"),
                    None::<&IStream>,
                    w!("Cache-Control: no-cache"),
                )?;
            view.cast::<ICoreWebView2_2>()?
                .NavigateWithWebResourceRequest(&request)?;
        }
        Ok(())
    }

    fn load_document(
        &self,
        view: &ICoreWebView2,
        url: &str,
        native_reload: bool,
        deadline: Instant,
        poll: impl FnMut() -> Result<()>,
    ) -> Result<String> {
        ensure!(self.origin.allows(url), Refused("origin"));
        let (tx, rx) = channel();
        let first = Rc::new(Cell::new(None));
        let tracked = first.clone();
        let expected = url.to_owned();
        let mut starting = 0;
        let mut completed = 0;
        // SAFETY: both listeners and the GET request belong to this view's STA.
        unsafe {
            view.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, event| {
                    if tracked.get().is_none()
                        && let Some(event) = event
                    {
                        let uri = policy::string(|out| event.Uri(out))?;
                        if uri == expected
                            || (native_reload
                                && uri.split('#').next() == expected.split('#').next())
                        {
                            let mut id = 0;
                            event.NavigationId(&mut id)?;
                            tracked.set(Some(id));
                        }
                    }
                    Ok(())
                })),
                &mut starting,
            )?;
            view.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, event| {
                    if let Some(event) = event {
                        let mut id = 0;
                        event.NavigationId(&mut id)?;
                        if first.get() == Some(id) {
                            let mut success = BOOL::default();
                            event.IsSuccess(&mut success)?;
                            let _ = tx.send(success.as_bool());
                        }
                    }
                    Ok(())
                })),
                &mut completed,
            )?;
            if native_reload {
                view.Reload()?;
            } else {
                self.request_get(view, url)?;
            }
        }
        let completed_request = wait(&rx, deadline, poll);
        unsafe {
            view.remove_NavigationStarting(starting)?;
            view.remove_NavigationCompleted(completed)?;
        }
        let ok = completed_request?;
        let committed = browser_proto::artifact_policy::url(view)?;
        ensure!(ok && self.origin.allows(&committed), Refused("navigation"));
        Ok(committed)
    }

    fn reload(
        &self,
        view: &ICoreWebView2,
        deadline: Instant,
        mut poll: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let source = browser_proto::artifact_policy::url(view)?;
        ensure!(self.origin.allows(&source), Refused("origin"));
        if self.history_move.can_reload_get() {
            // Native reload retains the current entry, its fragment, and the forward list.
            // The request guard revalidates GET and blocks an unexpected form body.
            self.history_move.rejected.set(false);
            self.history_move.reloading.set(true);
            let result = self.load_document(view, &source, true, deadline, &mut poll);
            self.history_move.reloading.set(false);
            if !self.history_move.rejected.get() {
                return result.map(|_| ());
            }
            if let Err(e) = result
                && e.downcast_ref::<Refused>()
                    .is_none_or(|e| e.0 != "navigation")
            {
                return Err(e);
            }
        }
        // Navigating straight to the current fragment can stay in the same document.
        let resource = source
            .split_once('#')
            .map_or(source.as_str(), |(url, _)| url);
        let committed = self.navigate_get(view, resource, deadline, &mut poll)?;
        if source == resource || committed != resource {
            // A redirect or a page-initiated route change owns its destination and fragment.
            return Ok(());
        }
        let expected = source.clone();
        let (tx, rx) = channel();
        let mut token = 0;
        // SAFETY: SourceChanged observes same-document navigations on this view's STA.
        unsafe {
            view.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |view, _| {
                    if let Some(view) = view
                        && browser_proto::artifact_policy::url(&view)? == expected
                    {
                        let _ = tx.send(());
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            view.Navigate(&HSTRING::from(source))?;
            wait(&rx, deadline, poll)?;
            view.remove_SourceChanged(token)?;
        }
        Ok(())
    }

    fn browser_pid(view: &ICoreWebView2) -> Result<u32> {
        let mut pid = 0;
        // SAFETY: the live view is on this STA and writes one browser PID to our buffer.
        unsafe { view.BrowserProcessId(&mut pid)? };
        ensure!(pid != 0, Refused("runtime"));
        Ok(pid)
    }

    fn verify_action(&self, view: &ICoreWebView2, browser_pid: u32) -> Result<()> {
        ensure!(Self::browser_pid(view)? == browser_pid, Refused("runtime"));
        ensure!(
            self.origin
                .allows(&browser_proto::artifact_policy::url(view)?),
            Refused("origin")
        );
        verify_udf(self.udf)?;
        self.verify_profile(view)
    }
}

#[cfg(test)]
mod exit_tests {
    use super::*;
    use std::sync::mpsc::Sender;
    use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

    thread_local! {
        static NOTICE: Cell<Option<Sender<()>>> = const { Cell::new(None) };
    }

    unsafe extern "system" fn notify(_: HWND, _: u32, _: usize, _: u32) {
        if let Some(tx) = NOTICE.take() {
            let _ = tx.send(());
        }
    }

    #[test]
    fn only_an_explicit_close_can_acknowledge_a_refused_open() {
        for (frame, expected) in [
            (Some(Ok(wire::Request::Close {})), true),
            (Some(Ok(wire::Request::Ping {})), false),
            (Some(Err(())), false),
            (None, false),
        ] {
            let (tx, rx) = channel();
            if let Some(frame) = frame {
                tx.send(frame).unwrap();
            }
            drop(tx);
            assert_eq!(close_requested_after_refusal(&rx, Instant::now()), expected);
        }
        let (_live, empty) = channel();
        assert!(!close_requested_after_refusal(&empty, Instant::now()));
    }

    #[test]
    fn a_late_browser_exit_can_still_acknowledge_close() {
        let (tx, rx) = channel();
        NOTICE.set(Some(tx));
        // A thread timer delivers the notice only when the helper pumps messages.
        // SAFETY: the callback uses this thread's channel and never opens a window.
        let timer = unsafe { SetTimer(None, 0, 1, Some(notify)) };
        assert_ne!(timer, 0);
        let closed_at = Instant::now() - Duration::from_millis(3176);
        let result = wait_for_browser_exit(&rx, closed_at);
        unsafe { KillTimer(None, timer) }.unwrap();
        let _ = NOTICE.take();
        result.unwrap();
    }
}
