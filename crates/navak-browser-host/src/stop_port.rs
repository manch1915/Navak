//! Installed native port for protective Stop, pairing and typed tab ownership.
mod tabs;
use navak_browser_host::frame::{read_frame, write_frame};
use navak_browser_host::manifest::Family;
use navak_browser_host::relay::{
    EXIT_BAD_FRAME, EXIT_BROWSER_GONE, EXIT_ENGINE_UNAVAILABLE, EXIT_OK,
};
use navak_ipc::{
    BrowserHostSync, BrowserPairState, Client, ClientConfig, HostStopState, NativeBrowserFamily,
};
use serde_json::{Value, json};
use std::io;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout_at};

// Leave time for process startup and teardown within the native host's five-second limit.
const LINK_BUDGET: Duration = Duration::from_secs(4);

fn emit(value: Value) -> bool {
    write_frame(&mut io::stdout().lock(), &value).is_ok()
}

fn unavailable() -> u8 {
    emit(json!({"type":"status","engine":"unavailable"}));
    EXIT_ENGINE_UNAVAILABLE
}

pub(super) fn run(family: Family) -> u8 {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(serve(family)),
        Err(_) => unavailable(),
    }
}

fn initial_report(family: Family, hello: &Value) -> HostStopState {
    HostStopState {
        stopped: hello.get("stopped").is_some_and(|v| *v != false),
        receipt: None,
        family: Some(match family {
            Family::Chromium => NativeBrowserFamily::Chromium,
            Family::Firefox => NativeBrowserFamily::Firefox,
        }),
    }
}

fn pairing_supported(family: Family, minor: u32, hello: &Value) -> bool {
    family == Family::Chromium
        && minor >= navak_ipc::BROWSER_PAIR_MINOR
        && hello["capabilities"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item.as_str() == Some("owner_pair_v1"))
        })
}

fn resume_supported(pairing: bool, minor: u32, hello: &Value) -> bool {
    pairing
        && minor >= navak_ipc::BROWSER_RESUME_MINOR
        && hello["capabilities"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item.as_str() == Some("owner_resume_v1"))
        })
}

fn welcome(tabs: bool, resume: bool) -> Value {
    let mut frame = json!({"type":"welcome","proto":navak_browser_host::PROTOCOL_VERSION,"paired":false,"native_pairing":true,"native_tabs":tabs});
    if resume {
        frame["native_resume"] = Value::Bool(true);
    }
    frame
}

#[derive(Default)]
struct StopEdges {
    input_sequence: u64,
    engine_sequence: u64,
}

impl StopEdges {
    fn observe(&mut self, frame: &Value) -> Option<bool> {
        // A Stop can arrive before welcome, when the extension has no negotiated counter.
        // It must not consume the extension's next sequence number.
        if let Some(n @ 1..=9_007_199_254_740_991) =
            frame.get("native_stop_sequence").and_then(Value::as_u64)
        {
            if n <= self.input_sequence {
                return Some(false);
            }
            self.input_sequence = n;
        }
        self.engine_sequence = self.engine_sequence.checked_add(1)?;
        Some(true)
    }
}

// Retry only a still-requested notice. A changed ticket must be delivered immediately.
fn notice_due(changed: bool, retry_at: &mut Option<Instant>, now: Instant) -> bool {
    if changed || retry_at.is_none_or(|deadline| now >= deadline) {
        *retry_at = Some(now + Duration::from_secs(2));
        true
    } else {
        false
    }
}

fn show_pair(
    previous: Option<&BrowserPairState>,
    next: &BrowserPairState,
    tabs: bool,
    resume: bool,
    retry_apply: &mut Option<Instant>,
) -> bool {
    if let Some(BrowserPairState::Recovering { ticket, .. }) = previous
        && !matches!(next,BrowserPairState::Recovering{ticket:new,..} if new==ticket)
        && !matches!(next,BrowserPairState::Paired{grant} if grant==&ticket.id)
        && !emit(json!({"type":"native_resume_clear"}))
    {
        return false;
    }
    match next {
        BrowserPairState::Available | BrowserPairState::Suspended { .. } => {
            if matches!(
                previous,
                Some(BrowserPairState::Available | BrowserPairState::Suspended { .. })
            ) {
                return true;
            }
            emit(welcome(tabs, resume))
        }
        BrowserPairState::Offered { ticket, .. } => {
            if matches!(previous, Some(BrowserPairState::Offered { ticket: sent, .. }) if sent == ticket)
            {
                return true;
            }
            emit(json!({"type":"pair","code":ticket.code,"offer":ticket.id}))
        }
        BrowserPairState::Recovering { ticket, phase } => {
            if !resume {
                return false;
            }
            let existing =
                matches!(previous,Some(BrowserPairState::Recovering{ticket:old,..}) if old==ticket);
            if !existing && !emit(json!({"type":"native_resume_offer","ticket":ticket})) {
                return false;
            }
            if *phase == navak_ipc::BrowserResumePhase::DesktopConfirmed
                && notice_due(previous != Some(next), retry_apply, Instant::now())
            {
                return emit(json!({"type":"native_resume_apply","ticket":ticket}));
            }
            true
        }
        BrowserPairState::Paired { grant } => {
            if matches!(previous, Some(BrowserPairState::Paired { grant: sent }) if sent == grant) {
                return true;
            }
            emit(json!({"type":"paired","grant":grant}))
        }
    }
}

async fn serve(family: Family) -> u8 {
    let startup = Instant::now() + LINK_BUDGET;
    let (tx, mut frames) = mpsc::channel(4);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let msg = read_frame(&mut input, 16384);
            let end = !matches!(msg, Ok(Some(_)));
            if tx.blocking_send(msg).is_err() || end {
                break;
            }
        }
    });
    let hello = match timeout_at(startup, frames.recv()).await {
        Ok(Some(Ok(Some(frame)))) => frame,
        Ok(None | Some(Ok(None))) => return EXIT_OK,
        Ok(Some(Err(_))) => return EXIT_BAD_FRAME,
        Err(_) => return unavailable(),
    };
    if hello["type"] != "hello" || hello["proto"] != navak_browser_host::PROTOCOL_VERSION {
        emit(json!({"type":"status","engine":"version_mismatch"}));
        return EXIT_BAD_FRAME;
    }
    let cfg = ClientConfig::new("navak-browser-host", env!("CARGO_PKG_VERSION"));
    let Ok(Ok(client)) = timeout_at(startup, Client::connect_installed(cfg)).await else {
        return unavailable();
    };
    let mut report = initial_report(family, &hello);
    let mut sent = None;
    let mut online = false;
    let pairing = pairing_supported(family, client.welcome().protocol_version.minor, &hello);
    let mut tab_link = tabs::TabLink::new(pairing, client.welcome().protocol_version.minor, &hello);
    let tabs = tab_link.enabled();
    let resume = resume_supported(pairing, client.welcome().protocol_version.minor, &hello);
    let mut edges = StopEdges::default();
    let mut decision = None;
    let mut retry_apply = None;
    let mut retry_stop = None;
    let mut tab_event = None;
    let mut shown = None;
    let mut confirmation = None;
    let mut next_poll = Instant::now();
    loop {
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(next_poll) => {}
            frame = frames.recv() => match frame {
                Some(Ok(Some(msg))) => match msg["type"].as_str() {
                    Some("stop") if resume => {
                        match edges.observe(&msg) {Some(true)=>{},Some(false)=>continue,None=>return unavailable()}
                        decision=None;
                        confirmation=None;
                        tab_event=None;
                        report.receipt=None;
                        report.stopped=true;
                    }
                    Some("stop") if !report.stopped => report.stopped = true,
                    Some("native_resume_confirm"|"native_resume_applied") if resume => {
                        use navak_ipc::{BrowserResumeDecision as D,BrowserResumePhase as P};
                        let Ok(ticket)=serde_json::from_value::<navak_ipc::BrowserPairTicket>(msg["ticket"].clone()) else{continue};
                        let Some(BrowserPairState::Recovering{ticket:expected,phase})=&shown else{continue};
                        if expected!=&ticket{continue}
                        decision=match (msg["type"].as_str(),phase){
                            (Some("native_resume_confirm"),P::Offered) if report.stopped=>Some(D::Confirm{ticket}),
                            (Some("native_resume_applied"),P::DesktopConfirmed) if report.stopped=>{
                                report.stopped=false;
                                report.receipt=None;
                                sent=None;
                                Some(D::Applied{ticket})
                            }
                            _=>continue,
                        };
                    }
                    Some("stop_applied") if report.receipt != sent && sent.as_deref().is_some_and(|id| Some(id) == msg["receipt"].as_str()) => {
                        report.stopped = true;
                        report.receipt.clone_from(&sent);
                    }
                    Some("native_tab_report") => {
                        let Some(event) = tab_link.report(&msg, shown.as_ref(), report.stopped) else { continue };
                        tab_event = Some(event);
                    }
                    Some("pair_confirm") if pairing && !report.stopped => {
                        let Some(BrowserPairState::Offered { ticket, browser_confirmed: false }) = &shown else { continue };
                        if msg["code"].as_str() != Some(ticket.code.as_str()) || msg["offer"].as_str() != Some(ticket.id.as_str()) {
                            continue;
                        }
                        confirmation = Some(ticket.clone());
                    }
                    Some("ping") => {
                        if !emit(json!({"type":"pong","id":msg["id"],"engine":true})) { return EXIT_BROWSER_GONE; }
                        continue;
                    }
                    _ => continue,
                },
                Some(Err(_)) => return EXIT_BAD_FRAME,
                _ => return EXIT_OK,
            },
        }
        let deadline = if online {
            Instant::now() + LINK_BUDGET
        } else {
            startup
        };
        let (reply, pair_state, tab_command) = if pairing {
            let request = BrowserHostSync {
                stop: report.clone(),
                confirm: confirmation.take(),
                tabs_capable: tabs,
                recovery: resume.then(|| navak_ipc::BrowserHostRecovery {
                    stop_sequence: edges.engine_sequence,
                    decision: decision.take(),
                }),
                tab_event: tab_event.take(),
            };
            match timeout_at(deadline, client.browser_host_sync(request)).await {
                Ok(Ok(answer)) => (answer.control, Some(answer.pairing), answer.tab_command),
                _ => return unavailable(),
            }
        } else {
            match timeout_at(deadline, client.browser_host_state(report.clone())).await {
                Ok(Ok(answer)) => (answer, None, None),
                _ => return unavailable(),
            }
        };
        // A slow IPC call must still leave time to receive EOF or a popup event.
        next_poll = Instant::now() + Duration::from_millis(350);
        if !online {
            if pairing {
                if !emit(welcome(tabs, resume)) {
                    return EXIT_BROWSER_GONE;
                }
                shown = Some(BrowserPairState::Available);
            } else if !emit(json!({"type":"status","engine":"stop_only"})) {
                return EXIT_BROWSER_GONE;
            }
            online = true;
        }
        if let Some(state) = pair_state {
            if !show_pair(shown.as_ref(), &state, tabs, resume, &mut retry_apply) {
                return EXIT_BROWSER_GONE;
            }
            shown = Some(state);
        }
        if let Some(command) = tab_link.command(
            tab_command.as_ref(),
            shown.as_ref(),
            report.stopped || reply.stop.is_some(),
        ) && !emit(json!({"type":"native_tab_command","command":command}))
        {
            return EXIT_BROWSER_GONE;
        }
        if let Some(challenge) = reply.stop {
            let changed = sent.as_ref() != Some(&challenge);
            let notify = if resume {
                notice_due(changed, &mut retry_stop, Instant::now())
            } else {
                changed
            };
            if !notify {
                continue;
            }
            if !emit(json!({"type":"protective_stop","receipt":challenge})) {
                return EXIT_BROWSER_GONE;
            }
            sent = Some(challenge);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pairing_needs_the_installed_family_both_versions_and_an_extension_that_supports_it() {
        let capable = json!({"capabilities":["owner_pair_v1"],"browser":"firefox"});
        assert!(pairing_supported(Family::Chromium, 81, &capable));
        assert!(!pairing_supported(Family::Chromium, 80, &capable));
        assert!(!pairing_supported(Family::Firefox, 81, &capable));
        assert!(!pairing_supported(
            Family::Chromium,
            81,
            &json!({"capabilities":"owner_pair_v1"})
        ));
    }

    #[test]
    fn greeting_cannot_select_the_family_or_capabilities() {
        for (family, expected, other) in [
            (Family::Chromium, NativeBrowserFamily::Chromium, "firefox"),
            (Family::Firefox, NativeBrowserFamily::Firefox, "chromium"),
        ] {
            let greeting =
                json!({"stopped":true,"browser":other,"family":other,"capabilities":["fixture"]});
            let report = initial_report(family, &greeting);
            assert!(report.stopped);
            assert_eq!(report.family, Some(expected));
        }
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn resume_needs_both_versions_and_stop_edges_are_idempotent() {
        let hello = json!({"capabilities":["owner_pair_v1","owner_resume_v1"]});
        assert!(!resume_supported(true, 82, &hello));
        assert!(!resume_supported(false, 83, &hello));
        assert!(!resume_supported(
            true,
            83,
            &json!({"capabilities":["owner_pair_v1"]})
        ));
        assert!(resume_supported(true, 83, &hello));
        assert_eq!(welcome(true, false).get("native_resume"), None);
        assert_eq!(welcome(true, true)["native_resume"], true);
        let event = |id| json!({"type":"stop","native_stop_sequence":id});
        let mut edges = StopEdges::default();
        assert_eq!(
            edges.observe(&json!({"type":"stop","stop_id":"first"})),
            Some(true)
        );
        assert_eq!(edges.engine_sequence, 1);
        assert_eq!(edges.observe(&event(1)), Some(true));
        assert_eq!(edges.engine_sequence, 2);
        assert_eq!(edges.observe(&event(1)), Some(false));
        assert_eq!(edges.observe(&event(3)), Some(true));
        assert_eq!(edges.observe(&event(2)), Some(false));
        assert_eq!(edges.engine_sequence, 3);
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;
    #[test]
    fn pending_notice_is_retried_and_a_new_decision_is_never_delayed() {
        let start = Instant::now();
        let mut next = None;
        assert!(notice_due(true, &mut next, start));
        assert!(!notice_due(
            false,
            &mut next,
            start + Duration::from_millis(300)
        ));
        assert!(notice_due(false, &mut next, start + Duration::from_secs(2)));
        assert!(notice_due(
            true,
            &mut next,
            start + Duration::from_millis(2100)
        ));
        assert!(!notice_due(
            false,
            &mut next,
            start + Duration::from_millis(2200)
        ));
    }
}
