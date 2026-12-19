use super::*;
use crate::browser_stop::BrowserStop;
use navak_ipc::{
    BrowserHostSync, BrowserHostSyncReply, BrowserPairRequest, HostStopState, NativeBrowserFamily,
};
use std::future::pending;

fn poll(
    service: &BrowserStop,
    id: u64,
    sequence: Option<u64>,
    stopped: bool,
    receipt: Option<String>,
    decision: Option<BrowserResumeDecision>,
) -> BrowserHostSyncReply {
    service
        .sync_pair(
            ConnectionId(id),
            83,
            BrowserHostSync {
                stop: HostStopState {
                    family: Some(NativeBrowserFamily::Chromium),
                    stopped,
                    receipt,
                },
                confirm: None,
                tabs_capable: true,
                tab_event: None,
                recovery: sequence.map(|stop_sequence| BrowserHostRecovery {
                    stop_sequence,
                    decision,
                }),
            },
            pending(),
        )
        .unwrap()
}
fn ticket(s: &BrowserPairState, expected: BrowserResumePhase) -> BrowserPairTicket {
    let BrowserPairState::Recovering { ticket, phase } = s else {
        panic!("expected a recovery offer")
    };
    assert_eq!(*phase, expected);
    ticket.clone()
}
fn acknowledge(s: &BrowserStop, id: u64, seq: u64) -> BrowserPairState {
    let challenge = poll(s, id, Some(seq), true, None, None)
        .control
        .stop
        .expect("stop challenge");
    poll(s, id, Some(seq), true, Some(challenge), None).pairing
}
fn desktop_choice(s: &BrowserStop, id: u64, t: &BrowserPairTicket) -> Result<(), RpcError> {
    let mut state = s.lock();
    let port = state.hosts[&ConnectionId(id)]
        .pairing
        .as_ref()
        .unwrap()
        .port
        .clone();
    state
        .peer_decision(
            BrowserPairRequest::Resume {
                port,
                ticket: t.clone(),
            },
            Instant::now(),
        )
        .map(|_| ())
}
fn applied_after_registration(
    s: &BrowserStop,
    id: u64,
    t: &BrowserPairTicket,
    now: Instant,
) -> bool {
    let mut state = s.lock();
    let id = ConnectionId(id);
    let mut pair = state.hosts[&id].pairing.as_ref().unwrap().clone();
    state.commit_recovery(id, &mut pair, t, || now, || true)
}

#[tokio::test]
async fn recovery_needs_the_popup_then_the_desktop_and_a_live_final_decision() {
    use BrowserResumePhase::{DesktopConfirmed, Offered, PopupConfirmed};
    let s = BrowserStop::default();
    poll(&s, 1, Some(0), false, None, None);
    poll(&s, 2, Some(0), false, None, None);
    s.lock().explicit_stop();
    let a = ticket(&acknowledge(&s, 1, 0), Offered);
    let b = ticket(&acknowledge(&s, 2, 0), Offered);
    assert_ne!(a.id, b.id);
    assert!(desktop_choice(&s, 1, &a).is_err());
    let foreign = poll(
        &s,
        1,
        Some(0),
        true,
        None,
        Some(BrowserResumeDecision::Confirm { ticket: b }),
    );
    assert_eq!(ticket(&foreign.pairing, Offered), a);
    let next = poll(
        &s,
        1,
        Some(0),
        true,
        None,
        Some(BrowserResumeDecision::Confirm { ticket: a.clone() }),
    );
    assert_eq!(ticket(&next.pairing, PopupConfirmed), a);
    assert!(desktop_choice(&s, 2, &a).is_err());
    desktop_choice(&s, 1, &a).unwrap();
    assert_eq!(
        ticket(
            &poll(&s, 1, Some(0), true, None, None).pairing,
            DesktopConfirmed
        ),
        a
    );
    // The pure fixture saved a decision but supplied no live desktop registration.
    let refused = poll(
        &s,
        1,
        Some(0),
        false,
        None,
        Some(BrowserResumeDecision::Applied { ticket: a }),
    );
    assert!(matches!(
        refused.pairing,
        BrowserPairState::Suspended { .. }
    ));
    assert!(s.lock().stopped);
}
#[tokio::test]
async fn one_fresh_grant_leaves_the_other_port_held_and_new_stop_cancels_it() {
    use BrowserResumePhase::Offered;
    let s = BrowserStop::default();
    poll(&s, 1, Some(0), false, None, None);
    poll(&s, 2, Some(0), false, None, None);
    s.lock().explicit_stop();
    let a = ticket(&acknowledge(&s, 1, 0), Offered);
    let b = ticket(&acknowledge(&s, 2, 0), Offered);
    poll(
        &s,
        1,
        Some(0),
        true,
        None,
        Some(BrowserResumeDecision::Confirm { ticket: a.clone() }),
    );
    desktop_choice(&s, 1, &a).unwrap();
    assert!(applied_after_registration(&s, 1, &a, Instant::now()));
    assert!(!applied_after_registration(&s, 1, &a, Instant::now()));
    assert_eq!(
        poll(&s, 1, Some(0), false, None, None).pairing,
        BrowserPairState::Paired {
            grant: a.id.clone()
        }
    );
    assert_eq!(
        ticket(&poll(&s, 2, Some(0), true, None, None).pairing, Offered),
        b
    );
    assert!(!s.lock().stopped);
    assert!(s.lock().hosts[&ConnectionId(2)].held);
    poll(&s, 2, Some(1), true, None, None);
    assert!(s.lock().stopped);
    assert!(s.lock().hosts[&ConnectionId(1)].held);
    let b2 = ticket(&acknowledge(&s, 2, 1), Offered);
    assert_ne!(b2.id, b.id);
    assert_eq!(
        ticket(&poll(&s, 2, Some(1), true, None, None).pairing, Offered),
        b2
    );
    assert!(desktop_choice(&s, 1, &a).is_err());
    assert!(desktop_choice(&s, 2, &b).is_err());
}
#[tokio::test]
async fn old_ports_block_recovery_and_intervening_stop_invalidates_desktop_approval() {
    use BrowserResumePhase::Offered;
    let s = BrowserStop::default();
    poll(&s, 1, Some(0), false, None, None);
    s.lock().explicit_stop();
    let a = ticket(&acknowledge(&s, 1, 0), Offered);
    poll(
        &s,
        1,
        Some(0),
        true,
        None,
        Some(BrowserResumeDecision::Confirm { ticket: a.clone() }),
    );
    desktop_choice(&s, 1, &a).unwrap();
    poll(&s, 2, None, false, None, None);
    assert!(!applied_after_registration(&s, 1, &a, Instant::now()));
    assert!(matches!(
        acknowledge(&s, 1, 0),
        BrowserPairState::Suspended { legacy_port: true }
    ));
    s.lock().hosts.remove(&ConnectionId(2));
    assert!(s.lock().stopped);
    let b = ticket(&poll(&s, 1, Some(0), true, None, None).pairing, Offered);
    assert_ne!(a.id, b.id);
    assert!(desktop_choice(&s, 1, &a).is_err());
    poll(
        &s,
        1,
        Some(0),
        true,
        None,
        Some(BrowserResumeDecision::Confirm { ticket: b.clone() }),
    );
    desktop_choice(&s, 1, &b).unwrap();
    assert!(!applied_after_registration(
        &s,
        1,
        &b,
        Instant::now() + std::time::Duration::from_secs(301)
    ));
    s.lock().explicit_stop();
    assert!(!applied_after_registration(&s, 1, &b, Instant::now()));
}

#[tokio::test]
async fn superseded_stop_waiter_cannot_count_the_new_receipt() {
    let s = BrowserStop::default();
    let a = ConnectionId(1);
    let old = ConnectionId(2);
    poll(&s, 1, Some(0), false, None, None);
    poll(&s, 2, None, false, None, None);
    s.lock().explicit_stop();
    let first = poll(&s, 1, Some(0), true, None, None).control.stop.unwrap();
    let legacy = poll(&s, 2, None, true, None, None).control.stop.unwrap();
    poll(&s, 2, None, true, Some(legacy.clone()), None);
    let initial = vec![(a, first.clone()), (old, legacy.clone())];
    s.lock().explicit_stop();
    let second = poll(&s, 1, Some(0), true, Some(first), None)
        .control
        .stop
        .unwrap();
    let latest = vec![(a, second.clone()), (old, legacy)];
    assert_eq!(s.lock().stop_receipts(&initial), (1, 0));
    assert_eq!(s.lock().stop_receipts(&latest), (1, 1));
    poll(&s, 1, Some(0), true, Some(second), None);
    assert_eq!(s.lock().stop_receipts(&initial), (1, 0));
    assert_eq!(s.lock().stop_receipts(&latest), (2, 0));
}

#[tokio::test]
async fn a_port_which_exited_while_the_desktop_guard_was_pending_cannot_publish() {
    let s = BrowserStop::default();
    let id = ConnectionId(7);
    poll(&s, 7, Some(0), false, None, None);
    s.lock().explicit_stop();
    let offer = ticket(&acknowledge(&s, 7, 0), BrowserResumePhase::Offered);
    poll(
        &s,
        7,
        Some(0),
        true,
        None,
        Some(BrowserResumeDecision::Confirm {
            ticket: offer.clone(),
        }),
    );
    desktop_choice(&s, 7, &offer).unwrap();
    let mut state = s.lock();
    let mut pair = state.hosts[&id].pairing.as_ref().unwrap().clone();
    assert!(!state.commit_recovery(id, &mut pair, &offer, Instant::now, || false));
    assert!(state.stopped && state.hosts[&id].held);
    assert_eq!(
        ticket(
            &state.hosts[&id].pairing.as_ref().unwrap().view,
            BrowserResumePhase::DesktopConfirmed
        ),
        offer
    );
}

#[tokio::test]
async fn final_native_check_cannot_extend_the_compared_codes_deadline() {
    let s = BrowserStop::default();
    let id = ConnectionId(12);
    poll(&s, 12, Some(0), false, None, None);
    s.lock().explicit_stop();
    let offer = ticket(&acknowledge(&s, 12, 0), BrowserResumePhase::Offered);
    poll(
        &s,
        12,
        Some(0),
        true,
        None,
        Some(BrowserResumeDecision::Confirm {
            ticket: offer.clone(),
        }),
    );
    desktop_choice(&s, 12, &offer).unwrap();
    let mut state = s.lock();
    let mut pair = state.hosts[&id].pairing.as_ref().unwrap().clone();
    let start = Instant::now();
    let after = std::cell::Cell::new(start);
    let live = || {
        after.set(start + std::time::Duration::from_secs(301));
        true
    };
    assert!(!state.commit_recovery(id, &mut pair, &offer, || after.get(), live));
    assert!(state.stopped && state.hosts[&id].held);
}
