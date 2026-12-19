//! One manual gesture on one owner view. The pipe supplies neither browser commands nor node IDs.
mod attributes;
mod details;
mod structure;

use super::*;
use crate::{
    PickAction,
    cdp_allowlist::Caller,
    cdp_method,
    wire::{Element, PickState},
};
use std::cell::RefCell;
use std::num::NonZeroU64;
use std::sync::mpsc::{Sender, sync_channel};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, CallDevToolsProtocolMethodCompletedHandler,
    DevToolsProtocolEventReceivedEventHandler,
};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::core::{HRESULT, implement};

const GESTURE_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
enum Setting {
    DomOn,
    OverlayOn,
    Search,
    Stop,
    OverlayOff,
    DomOff,
}

impl Setting {
    fn apply(
        self,
        view: &ICoreWebView2,
        deadline: Instant,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let (method, params) = match self {
            Self::DomOn => (cdp_method::checked(Caller::Owner, "DOM.enable")?, w!("{}")),
            Self::OverlayOn => (
                cdp_method::checked(Caller::Owner, "Overlay.enable")?,
                w!("{}"),
            ),
            // Suppress Chromium's metadata tooltip. The hover highlight only outlines the element.
            Self::Search => (
                cdp_method::checked(Caller::Owner, "Overlay.setInspectMode")?,
                w!(
                    r#"{"mode":"searchForNode","highlightConfig":{"showInfo":false,"contentColor":{"r":80,"g":140,"b":240,"a":0.25}}}"#
                ),
            ),
            Self::Stop => (
                cdp_method::checked(Caller::Owner, "Overlay.setInspectMode")?,
                w!(r#"{"mode":"none","highlightConfig":{}}"#),
            ),
            Self::OverlayOff => (
                cdp_method::checked(Caller::Owner, "Overlay.disable")?,
                w!("{}"),
            ),
            // Release the domain enabled by this native gesture, including on cancellation.
            Self::DomOff => (HSTRING::from("DOM.disable"), w!("{}")),
        };
        let (tx, rx) = channel();
        let completed =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
                let _ = tx.send(status.is_ok() && json.trim() == "{}");
                Ok(())
            }));
        // SAFETY: the method and parameters are fixed literals on the owning STA.
        unsafe { view.CallDevToolsProtocolMethod(&method, params, &completed)? };
        ensure!(wait(&rx, deadline, poll)?, Refused("picker"));
        Ok(())
    }
}

// The convenience callback copies unrestricted browser JSON into a String before calling Rust.
// Inspect the borrowed UTF-16 reply first, then deserialize and return only the bounded projection.
#[implement(ICoreWebView2CallDevToolsProtocolMethodCompletedHandler)]
struct BoundedReply {
    limit: usize,
    tx: Sender<Option<String>>,
}

impl ICoreWebView2CallDevToolsProtocolMethodCompletedHandler_Impl for BoundedReply_Impl {
    fn Invoke(&self, status: HRESULT, json: &PCWSTR) -> windows::core::Result<()> {
        let found = if status.is_ok() {
            // SAFETY: WebView2 keeps this terminated string alive through Invoke.
            unsafe { decode(json.0, self.limit) }
        } else {
            None
        };
        let _ = self.tx.send(found);
        Ok(())
    }
}

// SAFETY: the same live terminated-string contract as bounded_utf16.
unsafe fn decode(ptr: *const u16, limit: usize) -> Option<String> {
    let units = unsafe { bounded_utf16(ptr, limit) }?;
    let mut text = String::with_capacity(units.len());
    for ch in char::decode_utf16(units.iter().copied()) {
        let ch = ch.ok()?;
        if text.len() + ch.len_utf8() > limit {
            return None;
        }
        text.push(ch);
    }
    Some(text)
}

/// Read at most `limit` content units and their terminator, including for oversized replies.
///
/// SAFETY: `ptr` is null or points to a NUL-terminated UTF-16 string live for the returned borrow.
unsafe fn bounded_utf16<'a>(ptr: *const u16, limit: usize) -> Option<&'a [u16]> {
    if ptr.is_null() {
        return None;
    }
    for len in 0..=limit {
        // SAFETY: the preceding units were inspected one at a time and none was the terminator.
        if unsafe { *ptr.add(len) } == 0 {
            // SAFETY: exactly these len units preceded the live terminator, even for a short string.
            return Some(unsafe { std::slice::from_raw_parts(ptr, len) });
        }
    }
    None
}

pub(super) fn read_selected(
    view: &ICoreWebView2,
    node: u32,
    rich_css: Option<bool>,
    poll: &mut impl FnMut() -> Result<()>,
) -> Result<Option<Element>> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Pushed {
        node_ids: [u32; 1],
    }
    if node == 0 {
        return Ok(None);
    }
    let end = Instant::now() + CALL_TIMEOUT;
    let (tx, rx) = channel();
    let completed: ICoreWebView2CallDevToolsProtocolMethodCompletedHandler = BoundedReply {
        limit: structure::ROOT_LIMIT,
        tx,
    }
    .into();
    // SAFETY: prime only the root of the top-level document on this view's STA.
    unsafe {
        view.CallDevToolsProtocolMethod(
            &cdp_method::checked(Caller::Owner, "DOM.getDocument")?,
            w!(r#"{"depth":0,"pierce":false}"#),
            &completed,
        )?;
    }
    let Some(root) = wait(&rx, end, &mut *poll)?.and_then(|s| structure::Ancestry::root(&s)) else {
        return Ok(None);
    };
    let graph = Rc::new(RefCell::new(Some(root)));
    let events = graph.clone();
    let (changed, updates) = sync_channel(1);
    let mut listeners = Listeners(Vec::new());
    let (tx, rx) = channel();
    let completed: ICoreWebView2CallDevToolsProtocolMethodCompletedHandler = BoundedReply {
        limit: structure::PUSH_LIMIT,
        tx,
    }
    .into();
    // SAFETY: the receiver is scoped to this individual push. The only variable parameter
    // is one integer observed from the owner's native inspect event, never from the pipe.
    unsafe {
        let receiver = view.GetDevToolsProtocolEventReceiver(w!("DOM.setChildNodes"))?;
        let mut token = 0;
        receiver.add_DevToolsProtocolEventReceived(
            &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                // Do not retain a RefCell borrow over a COM call: event argument getters can reenter.
                let Some(limit) = events
                    .borrow()
                    .as_ref()
                    .map(structure::Ancestry::event_limit)
                else {
                    return Ok(());
                };
                let json = args.and_then(|args| {
                    if limit == 0 || Instant::now() >= end {
                        return None;
                    }
                    let ext = args
                        .cast::<ICoreWebView2DevToolsProtocolEventReceivedEventArgs2>()
                        .ok()?;
                    if !policy::string(|out| ext.SessionId(out)).ok()?.is_empty() {
                        return None;
                    }
                    let mut raw = windows::core::PWSTR::null();
                    args.ParameterObjectAsJson(&mut raw).ok()?;
                    let ptr = raw.0;
                    let _owned = webview2_com::CoTaskMemPWSTR::from(raw);
                    decode(ptr, limit)
                });
                let mut slot = events.borrow_mut();
                if json.and_then(|s| slot.as_mut()?.record(&s)).is_none() {
                    *slot = None;
                }
                let _ = changed.try_send(());
                Ok(())
            })),
            &mut token,
        )?;
        listeners.0.push(Box::new(move || {
            let _ = receiver.remove_DevToolsProtocolEventReceived(token);
        }));
        let params = HSTRING::from(format!(r#"{{"backendNodeIds":[{node}]}}"#));
        view.CallDevToolsProtocolMethod(
            w!("DOM.pushNodesByBackendIdsToFrontend"),
            &params,
            &completed,
        )?;
    }
    let Some(front) = wait(&rx, end, &mut *poll)?
        .and_then(|s| serde_json::from_str::<Pushed>(&s).ok())
        .map(|r| r.node_ids[0])
        .filter(|&id| id != 0)
    else {
        return Ok(None);
    };
    loop {
        let selected = {
            let slot = graph.borrow();
            let Some(graph) = slot.as_ref() else {
                return Ok(None);
            };
            if Instant::now() >= end {
                return Ok(None);
            }
            if graph.knows(front) {
                let Some(element) = graph.selected(front, node) else {
                    return Ok(None);
                };
                Some((element, graph.detail_context(front, node)))
            } else {
                None
            }
        };
        if let Some((mut element, selected)) = selected {
            drop(listeners);
            if let Some(css) = rich_css {
                let Some(details) = selected.collect(view, &element, css, end, poll)? else {
                    return Ok(None);
                };
                element.details = Some(details);
            }
            return Ok(Some(element));
        }
        // Completion and the event callbacks use different WebView2 interfaces. A runtime
        // may deliver the last list after the push reply; only a complete rooted chain counts.
        match wait(&updates, end, &mut *poll) {
            Err(e)
                if e.downcast_ref::<Refused>()
                    .is_some_and(|r| r.0 == "timeout") =>
            {
                return Ok(None);
            }
            done => done?,
        }
    }
}

#[derive(Default)]
struct Signal {
    invalid: Cell<bool>,
    node: Cell<Option<u32>>,
}

impl Signal {
    fn invalidate(&self) {
        self.invalid.set(true);
    }

    fn inspector_ended(&self) {
        // Chromium can finish inspect mode after reporting a selection. A subsequent real
        // Escape, explicit cancel, navigation, or mutation still retires that queued result.
        if self.node.get().is_none() {
            self.invalidate();
        }
    }
}

struct Listeners(Vec<Box<dyn FnOnce()>>);

impl Drop for Listeners {
    fn drop(&mut self) {
        for remove in self.0.drain(..) {
            remove();
        }
    }
}

impl Listeners {
    fn watch_document(&mut self, view: &ICoreWebView2, signal: &Rc<Signal>) -> Result<()> {
        // CSS child indexes can change without navigation or a different document URL.
        for event in [
            w!("DOM.documentUpdated"),
            w!("DOM.attributeModified"),
            w!("DOM.attributeRemoved"),
            w!("DOM.characterDataModified"),
            w!("DOM.childNodeInserted"),
            w!("DOM.childNodeRemoved"),
            w!("DOM.childNodeCountUpdated"),
        ] {
            // SAFETY: these fixed event subscriptions and their cleanup run on the view's STA.
            unsafe {
                let receiver = view.GetDevToolsProtocolEventReceiver(event)?;
                let flag = signal.clone();
                let mut token = 0;
                receiver.add_DevToolsProtocolEventReceived(
                    &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, _| {
                        flag.invalidate();
                        Ok(())
                    })),
                    &mut token,
                )?;
                self.0.push(Box::new(move || {
                    let _ = receiver.remove_DevToolsProtocolEventReceived(token);
                }));
            }
        }
        Ok(())
    }

    fn observe(
        &mut self,
        controller: &ICoreWebView2Controller,
        view: &ICoreWebView2,
        signal: &Rc<Signal>,
    ) -> Result<()> {
        // SAFETY: registrations and matching removals use the same controller/view on one STA.
        unsafe {
            let flag = signal.clone();
            let mut token = 0;
            view.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, _| {
                    flag.invalid.set(true);
                    Ok(())
                })),
                &mut token,
            )?;
            let source = view.clone();
            self.0.push(Box::new(move || {
                let _ = source.remove_NavigationStarting(token);
            }));
            let flag = signal.clone();
            view.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                    flag.invalid.set(true);
                    Ok(())
                })),
                &mut token,
            )?;
            let source = view.clone();
            self.0.push(Box::new(move || {
                let _ = source.remove_NavigationCompleted(token);
            }));
            let flag = signal.clone();
            view.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |_, _| {
                    flag.invalid.set(true);
                    Ok(())
                })),
                &mut token,
            )?;
            let source = view.clone();
            self.0.push(Box::new(move || {
                let _ = source.remove_SourceChanged(token);
            }));
            let flag = signal.clone();
            controller.add_AcceleratorKeyPressed(
                &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let mut key = 0;
                        args.VirtualKey(&mut key)?;
                        if key == u32::from(VK_ESCAPE.0) {
                            flag.invalid.set(true);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let source = controller.clone();
            self.0.push(Box::new(move || {
                let _ = source.remove_AcceleratorKeyPressed(token);
            }));
        }
        Ok(())
    }

    fn overlay(&mut self, view: &ICoreWebView2, signal: &Rc<Signal>) -> Result<()> {
        #[derive(serde::Deserialize)]
        struct Inspected {
            #[serde(rename = "backendNodeId")]
            id: std::num::NonZeroU32,
        }
        // SAFETY: these receivers observe only the current view and are removed on the same STA.
        unsafe {
            let receiver =
                view.GetDevToolsProtocolEventReceiver(w!("Overlay.inspectNodeRequested"))?;
            let flag = signal.clone();
            let mut token = 0;
            receiver.add_DevToolsProtocolEventReceived(
                &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                    if flag.invalid.get() || flag.node.get().is_some() {
                        return Ok(());
                    }
                    let selected = args.and_then(|args| {
                        let extended = args
                            .cast::<ICoreWebView2DevToolsProtocolEventReceivedEventArgs2>()
                            .ok()?;
                        if !policy::string(|out| extended.SessionId(out))
                            .ok()?
                            .is_empty()
                        {
                            return None;
                        }
                        let json = policy::string(|out| args.ParameterObjectAsJson(out)).ok()?;
                        if json.len() > 128 {
                            return None;
                        }
                        Some(serde_json::from_str::<Inspected>(&json).ok()?.id.get())
                    });
                    if let Some(node) = selected {
                        flag.node.set(Some(node));
                    } else {
                        flag.invalidate();
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            self.0.push(Box::new(move || {
                let _ = receiver.remove_DevToolsProtocolEventReceived(token);
            }));
            let receiver =
                view.GetDevToolsProtocolEventReceiver(w!("Overlay.inspectModeCanceled"))?;
            let flag = signal.clone();
            receiver.add_DevToolsProtocolEventReceived(
                &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, _| {
                    flag.inspector_ended();
                    Ok(())
                })),
                &mut token,
            )?;
            self.0.push(Box::new(move || {
                let _ = receiver.remove_DevToolsProtocolEventReceived(token);
            }));
        }
        Ok(())
    }
}

struct Gesture {
    ticket: NonZeroU64,
    deadline: Instant,
    hide_epoch: u64,
    signal: Rc<Signal>,
    navigation: Listeners,
    overlay: Listeners,
    dom_enabled: bool,
    overlay_enabled: bool,
}

impl Gesture {
    fn new(ticket: NonZeroU64, hide_epoch: u64) -> Self {
        Self {
            ticket,
            hide_epoch,
            deadline: Instant::now() + GESTURE_TIMEOUT,
            signal: Rc::default(),
            navigation: Listeners(Vec::new()),
            overlay: Listeners(Vec::new()),
            dom_enabled: false,
            overlay_enabled: false,
        }
    }

    fn prepare(
        &mut self,
        controller: &ICoreWebView2Controller,
        view: &ICoreWebView2,
        end: Instant,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        self.navigation.observe(controller, view, &self.signal)?;
        Setting::DomOn.apply(view, end, poll)?;
        self.dom_enabled = true;
        self.navigation.watch_document(view, &self.signal)?;
        Setting::OverlayOn.apply(view, end, poll)?;
        self.overlay_enabled = true;
        self.overlay.overlay(view, &self.signal)
    }
    fn valid(&self, visible: bool, epoch: u64) -> bool {
        visible
            && self.hide_epoch == epoch
            && !self.signal.invalid.get()
            && Instant::now() < self.deadline
    }

    fn stop_overlay(
        &mut self,
        view: &ICoreWebView2,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        self.overlay = Listeners(Vec::new());
        let end = Instant::now() + CALL_TIMEOUT;
        if self.overlay_enabled {
            Setting::Stop.apply(view, end, poll)?;
            Setting::OverlayOff.apply(view, end, poll)?;
            self.overlay_enabled = false;
        }
        Ok(())
    }

    fn stop(&mut self, view: &ICoreWebView2, poll: &mut impl FnMut() -> Result<()>) -> Result<()> {
        self.stop_overlay(view, poll)?;
        if self.dom_enabled {
            Setting::DomOff.apply(view, Instant::now() + CALL_TIMEOUT, poll)?;
            self.dom_enabled = false;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Picker {
    gesture: Option<Gesture>,
    delivery: Option<Gesture>,
}

impl Picker {
    /// Hold document and Escape subscriptions through the last origin check and pipe write.
    pub(super) fn delivery_is_current(
        &self,
        ticket: NonZeroU64,
        visible: bool,
        epoch: u64,
    ) -> bool {
        self.delivery.as_ref().is_some_and(|g| {
            g.ticket == ticket && g.dom_enabled && !g.overlay_enabled && g.valid(visible, epoch)
        })
    }

    pub(super) fn delivered(
        &mut self,
        view: &ICoreWebView2,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        if let Some(mut guard) = self.delivery.take() {
            guard.stop(view, poll)?;
        }
        Ok(())
    }

    pub(super) fn cancel(
        &mut self,
        view: &ICoreWebView2,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        if let Some(mut gesture) = self.gesture.take() {
            gesture.stop(view, poll)?;
        }
        Ok(())
    }

    pub(super) fn stale(&self, visible: bool, epoch: u64) -> bool {
        self.gesture
            .as_ref()
            .is_some_and(|g| !g.valid(visible, epoch))
    }

    pub(super) fn apply(
        &mut self,
        action: PickAction,
        ticket: NonZeroU64,
        tab: &Session<'_>,
        view: &ICoreWebView2,
        control: &mut Control,
    ) -> Result<PickState> {
        let visible = |control: &Control| {
            control.visible
                && control.rect[2] > 0
                && control.rect[3] > 0
                && Presentation::host_visible(tab.host)
        };
        let valid = |g: &Gesture, control: &Control| g.valid(visible(control), control.hide_epoch);
        match action {
            PickAction::Start => {
                self.cancel(view, &mut || control.poll())?;
                if !matches!(tab.profile, Profile::Owner) || !visible(control) {
                    return Ok(PickState::Cancelled);
                }
                let mut gesture = Gesture::new(ticket, control.hide_epoch);
                let armed = (|| -> Result<()> {
                    let end = Instant::now() + CALL_TIMEOUT;
                    gesture.prepare(&tab.controller, view, end, &mut || control.poll())?;
                    ensure!(valid(&gesture, control), Refused("picker"));
                    Setting::Search.apply(view, end, &mut || control.poll())
                })();
                if let Err(e) = armed {
                    // A timeout or a lost authority can leave an unacknowledged command in flight.
                    // The caller closes this controller, so it cannot affect a later gesture.
                    if e.downcast_ref::<Refused>().is_some_and(|e| e.0 != "picker")
                        || e.is::<crate::Closed>()
                    {
                        return Err(e);
                    }
                    gesture.stop(view, &mut || control.poll())?;
                    return Ok(PickState::Cancelled);
                }
                if !valid(&gesture, control) {
                    gesture.stop(view, &mut || control.poll())?;
                    return Ok(PickState::Cancelled);
                }
                self.gesture = Some(gesture);
                Ok(PickState::Pending)
            }
            PickAction::Read | PickAction::Cancel => {
                let Some(matching) = self.gesture.as_ref().filter(|g| g.ticket == ticket) else {
                    return Ok(PickState::Cancelled);
                };
                let node = matching.signal.node.get();
                let readable = matches!(action, PickAction::Read) && valid(matching, control);
                if readable && node.is_none() {
                    return Ok(PickState::Pending);
                }
                let mut gesture = self.gesture.take().ok_or(Refused("picker"))?;
                gesture.stop_overlay(view, &mut || control.poll())?;
                let element = match node.filter(|_| readable) {
                    Some(id) if valid(&gesture, control) => {
                        let rich = std::env::var_os("NAVAK_PREVIEW_PICK_DETAILS_V1").as_deref()
                            == Some(std::ffi::OsStr::new("1"));
                        match read_selected(view, id, rich.then_some(true), &mut || {
                            control.poll()?;
                            ensure!(valid(&gesture, control), Refused("selection-stale"));
                            Ok(())
                        }) {
                            Err(error)
                                if error
                                    .downcast_ref::<Refused>()
                                    .is_some_and(|r| r.0 == "selection-stale") =>
                            {
                                if rich {
                                    details::stop_css(view, &mut || control.poll())?;
                                }
                                None
                            }
                            selection => selection?,
                        }
                    }
                    _ => None,
                };
                Ok(match element {
                    Some(mut element) if valid(&gesture, control) => {
                        // Older engine installations strictly decode the original two fields.
                        if std::env::var_os("NAVAK_PREVIEW_PICK_FRAGMENT_V1").as_deref()
                            != Some(std::ffi::OsStr::new("1"))
                        {
                            element.inner = None;
                        }
                        self.delivery = Some(gesture);
                        PickState::Picked { element }
                    }
                    _ => {
                        gesture.stop(view, &mut || control.poll())?;
                        PickState::Cancelled
                    }
                })
            }
        }
    }
}

/// Exercises the actual Overlay event in the offscreen owner fixture, separately from pipe authority.
#[cfg(test)]
pub(super) fn from_fixture_click(
    tab: &Session<'_>,
    view: &ICoreWebView2,
    fault: &Cell<bool>,
    verify_surface: impl Fn() -> Result<()>,
    click_button: fn(&ICoreWebView2) -> Result<()>,
    rich_css: Option<bool>,
) -> Result<Element> {
    verify_surface()?;
    ensure!(matches!(tab.profile, Profile::Owner) && Presentation::host_visible(tab.host));
    tab.verify_profile(view)?;
    ensure!(browser_proto::artifact_policy::url(view)? == tab.origin.page());
    let mut gesture = Gesture::new(NonZeroU64::MIN, 0);
    let mut poll = || {
        ensure!(!fault.get(), "fixture policy failed");
        verify_surface()
    };
    let result = (|| -> Result<Element> {
        let end = Instant::now() + CALL_TIMEOUT;
        gesture.prepare(&tab.controller, view, end, &mut poll)?;
        Setting::Search.apply(view, end, &mut poll)?;
        ensure!(
            !gesture.signal.invalid.get() && gesture.signal.node.get().is_none(),
            "expected pending native selection"
        );
        click_button(view)?;
        let (tx, rx) = channel();
        let node = wait(&rx, Instant::now() + CALL_TIMEOUT, || {
            poll()?;
            ensure!(!gesture.signal.invalid.get(), "fixture gesture cancelled");
            if let Some(node) = gesture.signal.node.get() {
                let _ = tx.send(node);
            }
            Ok(())
        })
        .context("fixture click did not select a node")?;
        gesture.stop_overlay(view, &mut poll)?;
        let element = read_selected(view, node, rich_css, &mut poll)?
            .context("clicked fixture node could not be projected")?;
        ensure!(
            !gesture.signal.invalid.get(),
            "document changed during fixture selection"
        );
        Ok(element)
    })();
    let cleanup = gesture.stop(view, &mut poll);
    let element = result?;
    cleanup.context("disable the fixture picker")?;
    Ok(element)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finishing_inspection_keeps_a_click_but_explicit_invalidation_always_wins() {
        let pending = Signal::default();
        pending.inspector_ended();
        assert!(pending.invalid.get());
        let picked = Signal::default();
        picked.node.set(Some(7));
        picked.inspector_ended();
        assert!(!picked.invalid.get());
        picked.invalidate();
        picked.inspector_ended();
        assert!(picked.invalid.get());
    }

    #[test]
    fn mutation_after_snapshot_invalidates_delivery_with_the_same_page_and_ticket() {
        let ticket = NonZeroU64::MIN;
        let signal = Rc::new(Signal::default());
        let mut picker = Picker {
            gesture: None,
            delivery: Some(Gesture {
                ticket,
                deadline: Instant::now() + GESTURE_TIMEOUT,
                hide_epoch: 3,
                signal: signal.clone(),
                navigation: Listeners(Vec::new()),
                overlay: Listeners(Vec::new()),
                dom_enabled: true,
                overlay_enabled: false,
            }),
        };
        assert!(picker.delivery_is_current(ticket, true, 3));
        assert!(!picker.delivery_is_current(ticket, true, 4));
        picker.delivery.as_mut().unwrap().dom_enabled = false;
        assert!(!picker.delivery_is_current(ticket, true, 3));
        picker.delivery.as_mut().unwrap().dom_enabled = true;
        signal.invalidate();
        assert!(!picker.delivery_is_current(ticket, true, 3));
    }

    #[test]
    fn borrowed_utf16_stops_at_the_first_terminator_or_the_content_limit() {
        let empty = [0];
        let exact = [b'a' as u16, b'b' as u16, 0];
        let over = [1u16, 2, 3, 4, 0];
        // SAFETY: each non-null pointer refers to its own terminated live array, including
        // the one-unit buffer whose allocation is smaller than the requested scan limit.
        unsafe {
            assert_eq!(bounded_utf16(empty.as_ptr(), 64), Some([].as_slice()));
            assert_eq!(bounded_utf16(exact.as_ptr(), 2), Some(&exact[..2]));
            assert!(bounded_utf16(over.as_ptr(), 2).is_none());
            assert!(bounded_utf16(std::ptr::null(), 2).is_none());
        }
    }
}
