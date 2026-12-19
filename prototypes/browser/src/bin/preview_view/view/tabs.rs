use std::ops::Deref;

use super::*;
use crate::TabAction;
use crate::opening::{OpenReply, after_controller_close};

pub(super) mod agent;

const MAX_TABS: usize = 6;

/// An abort may arrive in the same input batch as its command, before either is dispatched.
fn discard_cancelled_agent(action: &mut Option<crate::Action>, abort: bool) -> bool {
    abort
        && action
            .take_if(|command| matches!(command, crate::Action::Agent(_)))
            .is_some()
}

fn next_id(count: usize, last: u32) -> Option<u32> {
    if count < MAX_TABS {
        last.checked_add(1)
    } else {
        None
    }
}

pub(super) struct Controller {
    raw: ICoreWebView2Controller,
    closed: Cell<bool>,
}

impl Controller {
    /// Preserve the native status in the fixture without closing the same controller again in Drop.
    #[cfg(test)]
    pub(super) fn close_for_fixture(&self) -> windows::core::Result<()> {
        if !self.closed.get() {
            // SAFETY: the test owns the live controller on its creating STA.
            unsafe { self.raw.Close()? };
            self.closed.set(true);
        }
        Ok(())
    }

    fn close(&self) -> Result<()> {
        if !self.closed.get() {
            // SAFETY: the browser STA owns this controller through its last close.
            unsafe { self.raw.Close() }.map_err(|_| Refused("browser_exit"))?;
            self.closed.set(true);
        }
        Ok(())
    }
}

impl Deref for Controller {
    type Target = ICoreWebView2Controller;

    fn deref(&self) -> &Self::Target {
        &self.raw
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

pub(super) struct Project<'a> {
    pub(super) host: HWND,
    pub(super) env: &'a ICoreWebView2Environment,
    pub(super) profile: Profile,
    pub(super) udf: &'a Path,
    pub(super) origin: Rc<LocalOrigin>,
}

impl<'a> Project<'a> {
    pub(super) fn session(
        &self,
        deadline: Instant,
        poll: impl FnMut() -> Result<()>,
    ) -> Result<Session<'a>> {
        let env10 = self.env.cast::<ICoreWebView2Environment10>()?;
        let options = named_controller_options(&env10, self.profile)?;
        let (tx, rx) = channel();
        let created =
            CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |status, raw| {
                let result = status.and_then(|()| {
                    let controller = Controller {
                        raw: raw.ok_or_else(|| {
                            windows::core::Error::from_hresult(
                                windows::Win32::Foundation::E_POINTER,
                            )
                        })?,
                        closed: Cell::new(false),
                    };
                    // SAFETY: hide the controller in its creation callback, before handing it to the loop.
                    unsafe { controller.SetIsVisible(false)? };
                    Ok(controller)
                });
                // A late result is dropped on this STA, including a queued result after cancellation.
                let _ = tx.send(result);
                Ok(())
            }));
        // SAFETY: the environment, options, host and callback all belong to this STA.
        unsafe { env10.CreateCoreWebView2ControllerWithOptions(self.host, &options, &created)? };
        Ok(Session {
            host: self.host,
            controller: wait(&rx, deadline, poll)??,
            env: self.env,
            profile: self.profile,
            udf: self.udf,
            origin: self.origin.clone(),
            history_move: Rc::default(),
        })
    }

    fn open(
        &self,
        id: u32,
        keyboard: Option<(HWND, u32)>,
        deadline: Instant,
        mut poll: impl FnMut() -> Result<()>,
    ) -> Result<Tab<'a>> {
        let session = self.session(deadline, &mut poll)?;
        let ready = (|| -> Result<_> {
            // SAFETY: the controller is hidden and its first navigation still belongs to this STA.
            let view = unsafe { session.controller.CoreWebView2()? };
            let mut presentation = Presentation::new(&session.controller, &view)?;
            presentation.set_visible(false)?;
            session.verify_profile(&view)?;
            let initial_owner = (id == 1 && matches!(self.profile, Profile::Owner))
                .then(|| session.history_move.owner_open.begin(self.origin.page()));
            let fault = policy::install(
                &session.controller,
                self.env,
                self.origin.clone(),
                session.history_move.clone(),
            )?;
            let failed = fault.clone();
            let mut token = 0;
            unsafe {
                view.add_ProcessFailed(
                    &ProcessFailedEventHandler::create(Box::new(move |_, _| {
                        failed.set(true);
                        Ok(())
                    })),
                    &mut token,
                )?;
            }
            poll()?;
            let mut check = || {
                ensure!(!fault.get(), Refused("runtime"));
                poll()
            };
            if let Some(initial) = &initial_owner {
                session.request_get(&view, self.origin.page())?;
                session.wait_for_owner_document(&view, initial, deadline, &mut check)?;
            } else {
                session.navigate_get(&view, self.origin.page(), deadline, &mut check)?;
            }
            session.verify_profile(&view)?;
            if let Some((parent, pid)) = keyboard {
                crate::shortcut::install(&session.controller, self.host, parent, pid)?;
            }
            Ok((view, presentation, fault, initial_owner))
        })();
        let (view, presentation, fault, initial_owner) = match ready {
            Ok(ready) => ready,
            Err(error) => {
                return after_controller_close(Err(error), session.controller.close());
            }
        };
        Ok(Tab {
            id,
            session,
            view,
            presentation,
            fault,
            initial_owner,
            viewport: Viewport::default(),
            picker: picker::Picker::default(),
        })
    }
}

pub(super) struct Tab<'a> {
    id: u32,
    pub(super) session: Session<'a>,
    pub(super) view: ICoreWebView2,
    presentation: Presentation,
    fault: Rc<Cell<bool>>,
    initial_owner: Option<Receiver<()>>,
    viewport: Viewport,
    picker: picker::Picker,
}

impl Tab<'_> {
    fn frame_stamp(
        &self,
        tab: std::num::NonZeroU64,
        control: &Control,
    ) -> Option<(std::num::NonZeroU64, u64, capture::Size)> {
        if u64::from(self.id) != tab.get()
            || !matches!(self.session.profile, Profile::Owner)
            || !self.session.origin.page().starts_with("http://")
            || self.fault.get()
            || !control.visible
            || control.dirty
            || control.action.is_some()
            || !Presentation::host_visible(self.session.host)
        {
            return None;
        }
        Some((
            self.session.history_move.frame_revision()?,
            control.hide_epoch,
            capture::Size::controller(&self.session.controller)?,
        ))
    }

    fn emit_frame(
        &self,
        action: crate::FrameAction,
        tab: std::num::NonZeroU64,
        requested_visibility: Option<u64>,
        control: &mut Control,
        pid: u32,
    ) -> Result<()> {
        let start = self.frame_stamp(tab, control).ok_or(Refused("capture"))?;
        ensure!(requested_visibility == Some(start.1), Refused("capture"));
        let mut check = || {
            control.poll_runtime(&self.fault)?;
            ensure!(
                self.frame_stamp(tab, control) == Some(start),
                Refused("capture")
            );
            Ok(())
        };
        let reply = action.reply(tab, start.0, || {
            capture::png(&self.view, start.2, &mut check)
        })?;
        pump(Duration::ZERO);
        self.session.verify_action(&self.view, pid)?;
        check()?;
        if let crate::FrameAction::Pin(document) = action {
            let pin = self
                .session
                .history_move
                .pin(document)
                .ok_or(Refused("capture"))?;
            wire::emit(reply)?;
            // Once pinned, any error must close the controller rather than let a
            // different document load under an outstanding grant.
            control.wait_release(tab, document, &self.fault)?;
            drop(pin);
            return wire::emit(Reply::DocumentReleased { tab, document });
        }
        wire::emit(reply)
    }
    fn fit(
        &mut self,
        rect: [i32; 4],
        preset: wire::Preset,
        deadline: Instant,
        poll: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        // SAFETY: bounds are relative to the same shared host, even while this tab is hidden.
        unsafe {
            self.session.controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: rect[2],
                bottom: rect[3],
            })?
        };
        if self.viewport.matches(preset) {
            self.viewport
                .refit(&self.session.controller, &self.view, rect, deadline, poll)
        } else {
            self.viewport.select(
                preset,
                &self.session.controller,
                &self.view,
                rect,
                deadline,
                poll,
            )
        }
    }
}

pub(super) struct TabSet<'a> {
    project: Project<'a>,
    keyboard: Option<(HWND, u32)>,
    items: Vec<Tab<'a>>,
    agent: Option<agent::PrivateTab<'a>>,
    active: usize,
    last_id: u32,
    last_pick: u64,
    browser_pid: u32,
    preset: wire::Preset,
}

impl<'a> TabSet<'a> {
    pub(super) fn open(
        project: Project<'a>,
        keyboard: Option<(HWND, u32)>,
        deadline: Instant,
        poll: impl FnMut() -> Result<()>,
    ) -> Result<Self> {
        let first = project.open(1, keyboard, deadline, poll)?;
        let browser_pid = Session::browser_pid(&first.view)?;
        Ok(Self {
            project,
            keyboard,
            items: vec![first],
            agent: None,
            active: 0,
            last_id: 1,
            last_pick: 0,
            browser_pid,
            preset: wire::Preset::Responsive,
        })
    }

    pub(super) fn current(&self) -> &Tab<'a> {
        &self.items[self.active]
    }

    fn state(&self, rejected: bool) -> wire::Tabs {
        wire::Tabs {
            active: self.current().id,
            items: self.items.iter().map(|t| t.id).collect(),
            rejected,
        }
    }

    fn activate(&mut self, index: usize) -> Result<bool> {
        if self.active == index {
            return Ok(true);
        }
        crate::shortcut::cancel();
        let host = self.project.host;
        if self.items[self.active]
            .presentation
            .set_visible(false)
            .is_err()
            || self.items[index].presentation.sync(host).is_err()
        {
            self.items[index].presentation.set_visible(false)?;
            self.items[self.active].presentation.sync(host)?;
            return Ok(false);
        }
        self.active = index;
        Ok(true)
    }

    pub(super) fn apply(
        &mut self,
        action: TabAction,
        rect: [i32; 4],
        deadline: Instant,
        mut poll: impl FnMut() -> Result<()>,
    ) -> Result<wire::Tabs> {
        ensure!(
            matches!(self.project.profile, Profile::Owner),
            Refused("protocol")
        );
        match action {
            TabAction::Read => {}
            TabAction::New => {
                let Some(id) = next_id(self.items.len(), self.last_id) else {
                    return Ok(self.state(true));
                };
                self.last_id = id;
                let mut interrupted = false;
                let mut checked_poll = || poll().inspect_err(|_| interrupted = true);
                let result = self
                    .project
                    .open(id, self.keyboard, deadline, &mut checked_poll);
                let result = result.and_then(|mut tab| {
                    let ready = (|| {
                        ensure!(
                            Session::browser_pid(&tab.view)? == self.browser_pid,
                            Refused("runtime")
                        );
                        tab.fit(rect, self.preset, deadline, &mut checked_poll)?;
                        ensure!(!tab.fault.get(), Refused("runtime"));
                        Ok(())
                    })();
                    if let Err(error) = ready {
                        tab.session.controller.close()?;
                        return Err(error);
                    }
                    Ok(tab)
                });
                let tab = match result {
                    Ok(tab) => tab,
                    Err(e)
                        if interrupted
                            || e.downcast_ref::<Refused>()
                                .is_some_and(|r| r.0 == "browser_exit") =>
                    {
                        return Err(e);
                    }
                    Err(_) => return Ok(self.state(true)),
                };
                self.items.push(tab);
                if !matches!(self.activate(self.items.len() - 1), Ok(true)) {
                    let tab = self.items.pop().ok_or(Refused("runtime"))?;
                    tab.session.controller.close()?;
                    self.items[self.active]
                        .presentation
                        .sync(self.project.host)?;
                    return Ok(self.state(true));
                }
            }
            TabAction::Select(id) | TabAction::Close(id) => {
                let closing = matches!(action, TabAction::Close(_));
                let preset = self.preset;
                return self.select_or_close(id, closing, |tab| {
                    tab.fit(rect, preset, deadline, &mut poll)
                });
            }
        }
        Ok(self.state(false))
    }

    pub(super) fn select_or_close(
        &mut self,
        id: u32,
        closing: bool,
        prepare: impl FnOnce(&mut Tab<'a>) -> Result<()>,
    ) -> Result<wire::Tabs> {
        let Some(index) = self.items.iter().position(|t| t.id == id) else {
            return Ok(self.state(true));
        };
        if closing && self.items.len() == 1 {
            return Ok(self.state(true));
        }
        let next = if !closing {
            index
        } else if index != self.active {
            self.active
        } else if index + 1 < self.items.len() {
            index + 1
        } else {
            index - 1
        };
        if self.active != next {
            let tab = &mut self.items[next];
            ensure!(
                Session::browser_pid(&tab.view)? == self.browser_pid
                    && self
                        .project
                        .origin
                        .allows(&browser_proto::artifact_policy::url(&tab.view)?),
                Refused("origin")
            );
            tab.session.verify_profile(&tab.view)?;
            match prepare(tab) {
                Err(e)
                    if e.downcast_ref::<Refused>()
                        .is_some_and(|e| e.0 == "viewport") =>
                {
                    return Ok(self.state(true));
                }
                result => result?,
            }
            if !self.activate(next)? {
                return Ok(self.state(true));
            }
        }
        if closing {
            self.items[index].session.controller.close()?;
            self.items.remove(index);
            if self.active > index {
                self.active -= 1;
            }
        }
        Ok(self.state(false))
    }

    pub(super) fn close_all(&mut self) -> Result<()> {
        let mut first_failure = agent::close(&mut self.agent);
        for tab in self.items.drain(..) {
            let closed = tab.session.controller.close();
            first_failure = first_failure.and(closed);
        }
        first_failure
    }
}

pub(super) fn run(
    project: Project<'_>,
    control: &mut Control,
    deadline: Instant,
    opening: &mut OpenReply,
) -> Result<()> {
    let keyboard =
        matches!(project.profile, Profile::Owner).then_some((control.parent, control.pid));
    verify_udf(project.udf)?;
    let mut tabs = TabSet::open(project, keyboard, deadline, || control.poll())?;
    let result = tabs.serve(control, opening, deadline);
    after_controller_close(result, tabs.close_all())
}

impl TabSet<'_> {
    pub(super) fn set_viewport(
        &mut self,
        preset: wire::Preset,
        rect: [i32; 4],
        deadline: Instant,
        poll: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let tab = &mut self.items[self.active];
        tab.viewport.select(
            preset,
            &tab.session.controller,
            &tab.view,
            rect,
            deadline,
            poll,
        )?;
        self.preset = preset;
        Ok(())
    }

    pub(super) fn check_faults(&self) -> Result<()> {
        ensure!(
            self.items.iter().all(|tab| !tab.fault.get()),
            Refused("runtime")
        );
        Ok(())
    }

    pub(super) fn confirm_initial_owner(
        &mut self,
        deadline: Instant,
        mut poll: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let changed = self.items[self.active]
            .initial_owner
            .take()
            .ok_or(Refused("navigation"))?;
        let first = self.current();
        first
            .session
            .wait_for_owner_document(&first.view, &changed, deadline, || {
                poll()?;
                self.check_faults()
            })
    }

    fn serve(
        &mut self,
        control: &mut Control,
        opening: &mut OpenReply,
        deadline: Instant,
    ) -> Result<()> {
        let first = self.current();
        first.session.layout(control, false)?;
        first.session.verify_action(&first.view, self.browser_pid)?;
        if matches!(self.project.profile, Profile::Owner) {
            self.confirm_initial_owner(deadline, || control.poll())?;
        }
        let first = self.current();
        opening.ready(
            Reply::Ready {
                browser_pid: self.browser_pid,
                agent_geometry_v1: control.controller.geometry_requested().then_some(true),
                agent_snapshot_v1: control.controller.snapshot_requested().then_some(true),
            },
            wire::emit,
        )?;
        first.session.history_move.owner_open.published();
        control.accepts_actions = matches!(self.project.profile, Profile::Owner);
        first.session.layout(control, true)?;
        self.items[self.active]
            .presentation
            .sync(self.project.host)?;
        let mut next_check = Instant::now() + Duration::from_secs(1);
        loop {
            self.check_faults()?;
            control.poll()?;
            if discard_cancelled_agent(&mut control.action, control.abort_agent) {
                wire::emit(Reply::Agent {
                    data: crate::agent_wire::Data::Expired {},
                })?;
            }
            if control.abort_agent && control.action.is_none() {
                agent::close(&mut self.agent)?;
                control.abort_agent = false;
                wire::emit(Reply::AgentAborted {})?;
            }
            let tab = &mut self.items[self.active];
            let refit = control.dirty || Instant::now() >= next_check;
            if control.dirty {
                tab.session.layout(control, true)?;
            }
            if refit {
                tab.presentation.sync(self.project.host)?;
                tab.viewport.refit(
                    &tab.session.controller,
                    &tab.view,
                    control.rect,
                    Instant::now() + Duration::from_secs(3),
                    || control.poll_runtime(&tab.fault),
                )?;
            }
            if tab.picker.stale(
                control.visible && Presentation::host_visible(self.project.host),
                control.hide_epoch,
            ) {
                tab.picker
                    .cancel(&tab.view, &mut || control.poll_runtime(&tab.fault))?;
            }
            if let Some(action) = control.action.take() {
                control.accepts_actions = false;
                self.check_faults()?;
                let action = match action {
                    crate::Action::Owner(action) => action,
                    crate::Action::Agent(action) => {
                        if let crate::AgentAction::Step(
                            ticket,
                            crate::agent_wire::Step::PinSnapshot,
                        ) = action
                        {
                            agent::pin_result(
                                self.agent.as_ref(),
                                ticket,
                                control,
                                self.browser_pid,
                            )?;
                            control.accepts_actions = true;
                            continue;
                        }
                        let mut lost_control = false;
                        let data = agent::apply(
                            &mut self.agent,
                            &self.project,
                            self.browser_pid,
                            action,
                            control.rect,
                            Instant::now() + crate::agent_wire::ACTION_TIMEOUT,
                            || {
                                control.poll().inspect_err(|_| lost_control = true)?;
                                ensure!(!control.abort_agent, Refused("agent_revoked"));
                                Ok(())
                            },
                        );
                        let data = match data {
                            Ok(data) => data,
                            Err(error)
                                if lost_control
                                    || error
                                        .downcast_ref::<Refused>()
                                        .is_some_and(|reason| reason.0 == "browser_exit") =>
                            {
                                return Err(error);
                            }
                            Err(_) => {
                                // Navigation, runtime and profile failures on this controller
                                // withhold its result without tearing down the owner's page.
                                agent::close(&mut self.agent)?;
                                crate::agent_wire::Data::Expired {}
                            }
                        };
                        wire::emit(Reply::Agent { data })?;
                        control.accepts_actions = true;
                        continue;
                    }
                };
                let tab = &mut self.items[self.active];
                if let Err(error) = tab.session.verify_action(&tab.view, self.browser_pid) {
                    if matches!(&action, OwnerAction::Frame(..))
                        && error
                            .downcast_ref::<Refused>()
                            .is_some_and(|e| e.0 == "origin")
                    {
                        wire::emit(Reply::Error { code: "capture" })?;
                        control.accepts_actions = true;
                        continue;
                    }
                    return Err(error);
                }
                let deadline = Instant::now() + Duration::from_secs(15);
                let fault = tab.fault.clone();
                if matches!(
                    &action,
                    OwnerAction::Reload
                        | OwnerAction::Navigation(
                            crate::NavigationAction::Back
                                | crate::NavigationAction::Forward
                                | crate::NavigationAction::Visit(_)
                        )
                        | OwnerAction::Tabs(
                            TabAction::New | TabAction::Select(_) | TabAction::Close(_)
                        )
                ) {
                    tab.picker
                        .cancel(&tab.view, &mut || control.poll_runtime(&fault))?;
                }
                let hide_epoch = control.hide_epoch;
                let mut reply = match action {
                    OwnerAction::Frame(request, id, visibility) => {
                        if let Err(error) =
                            tab.emit_frame(request, id, visibility, control, self.browser_pid)
                        {
                            if !error
                                .downcast_ref::<Refused>()
                                .is_some_and(|e| matches!(e.0, "capture" | "timeout" | "origin"))
                            {
                                return Err(error);
                            }
                            wire::emit(Reply::Error { code: "capture" })?;
                        }
                        control.accepts_actions = true;
                        continue;
                    }
                    OwnerAction::Pick(action, id, ticket) => {
                        let start = matches!(action, crate::PickAction::Start);
                        let result = if tab.id != id.get()
                            || (start && ticket.get() <= self.last_pick)
                        {
                            wire::PickState::Cancelled
                        } else {
                            if start {
                                self.last_pick = ticket.get();
                            }
                            tab.picker
                                .apply(action, ticket, &tab.session, &tab.view, control)?
                        };
                        Reply::Picker {
                            tab: id,
                            ticket,
                            result,
                        }
                    }
                    OwnerAction::Reload => {
                        tab.session
                            .reload(&tab.view, deadline, || control.poll_runtime(&fault))?;
                        Reply::Applied
                    }
                    OwnerAction::Viewport(preset) => {
                        self.set_viewport(
                            preset,
                            control.rect,
                            Instant::now() + Duration::from_secs(3),
                            || control.poll_runtime(&fault),
                        )?;
                        Reply::Applied
                    }
                    OwnerAction::Navigation(action) => Reply::Navigation(tab.session.navigate(
                        &tab.view,
                        action,
                        deadline,
                        || control.poll_runtime(&fault),
                    )?),
                    OwnerAction::Tabs(action) => {
                        Reply::Tabs(self.apply(action, control.rect, deadline, || {
                            control.poll_runtime(&fault)
                        })?)
                    }
                };
                self.check_faults()?;
                control.poll()?;
                let tab = self.current();
                tab.session.verify_action(&tab.view, self.browser_pid)?;
                if let Reply::Picker { result, ticket, .. } = &mut reply {
                    let visible = control.visible && Presentation::host_visible(self.project.host);
                    if !visible
                        || control.hide_epoch != hide_epoch
                        || (matches!(result, wire::PickState::Picked { .. })
                            && !tab.picker.delivery_is_current(
                                *ticket,
                                visible,
                                control.hide_epoch,
                            ))
                    {
                        *result = wire::PickState::Cancelled;
                    }
                }
                wire::emit(reply)?;
                control.accepts_actions = true;
                // A client may send its next command as soon as it sees the reply. Queue it
                // while the previous gesture's DOM subscription is being retired.
                let tab = &mut self.items[self.active];
                tab.picker
                    .delivered(&tab.view, &mut || control.poll_runtime(&tab.fault))?;
            }
            if Instant::now() >= next_check {
                verify_udf(self.project.udf)?;
                next_check = Instant::now() + Duration::from_secs(1);
            }
            if control.dirty || control.action.is_some() || control.abort_agent {
                continue;
            }
            if std::mem::take(&mut control.ping_pending) {
                wire::emit(Reply::Pong)?;
            }
            pump(next_check.saturating_duration_since(Instant::now()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abort_retires_only_a_pending_private_command_before_dispatch() {
        let step = || {
            crate::Action::Agent(crate::AgentAction::Step(
                std::num::NonZeroU64::MIN,
                crate::agent_wire::Step::Phone,
            ))
        };
        let mut pending = Some(step());
        assert!(!discard_cancelled_agent(&mut pending, false));
        assert!(pending.is_some());
        assert!(discard_cancelled_agent(&mut pending, true));
        assert!(pending.is_none());
        assert!(!discard_cancelled_agent(&mut pending, true));
        let mut owner = Some(crate::Action::Owner(OwnerAction::Reload));
        assert!(!discard_cancelled_agent(&mut owner, true));
        assert!(matches!(
            owner,
            Some(crate::Action::Owner(OwnerAction::Reload))
        ));
    }

    #[test]
    fn six_tabs_or_exhausted_ids_refuse_another_controller() {
        assert_eq!(next_id(5, 9), Some(10));
        assert_eq!(next_id(6, 9), None);
        assert_eq!(next_id(1, u32::MAX), None);
    }
}
