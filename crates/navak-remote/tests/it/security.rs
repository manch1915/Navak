//! Pairing, tokens, revocation, rate limits and the journal, end to end through the public
//! API with a manual clock.

#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use navak_remote::clock::{DAY, MINUTE};
use navak_remote::{
    AuditAction, AuthError, ConnectionPort, Device, DeviceId, DeviceStore, DeviceToken, Forbidden,
    GateConfig, ManualClock, MemoryAuditLog, MemoryDeviceStore, MemoryOutboxRisks, OsEntropy,
    PairingConfig, PairingError, PairingLink, PairingState, Pairings, RemoteCaller, RemoteGate,
    Risk, Scope, Scopes, check_code,
};

const PEER: &str = "100.64.0.7";
const PHONE_KEY: &str = "04aa11bb22cc33dd44ee55ff6600112233445566778899aabbccddeeff00112233";

#[derive(Default)]
struct RecordingPort {
    closed: Mutex<Vec<DeviceId>>,
    all: AtomicUsize,
}

impl ConnectionPort for RecordingPort {
    fn close_device(&self, device: &DeviceId) -> usize {
        self.closed.lock().unwrap().push(device.clone());
        1
    }

    fn close_all(&self) -> usize {
        self.all.fetch_add(1, Ordering::SeqCst);
        0
    }
}

struct World {
    clock: ManualClock,
    store: Arc<MemoryDeviceStore>,
    audit: Arc<MemoryAuditLog>,
    port: Arc<RecordingPort>,
    risks: Arc<MemoryOutboxRisks>,
    pairings: Pairings,
    gate: RemoteGate,
}

fn world() -> World {
    let clock = ManualClock::new(1_800_000_000_000);
    let store = Arc::new(MemoryDeviceStore::new());
    let audit = Arc::new(MemoryAuditLog::new(10_000));
    let port = Arc::new(RecordingPort::default());
    let risks = Arc::new(MemoryOutboxRisks::new());
    let pairings = Pairings::new(
        PairingConfig::default(),
        Arc::new(clock.clone()),
        Arc::new(OsEntropy),
        audit.clone(),
    );
    let gate = RemoteGate::new(
        GateConfig::default(),
        store.clone(),
        audit.clone(),
        Arc::new(clock.clone()),
        port.clone(),
        risks.clone(),
    );
    World {
        clock,
        store,
        audit,
        port,
        risks,
        pairings,
        gate,
    }
}

/// The happy path: offer, claim, confirm on the machine, finish.
fn pair(w: &World, scopes: Scopes) -> (Device, DeviceToken) {
    let offer = w.pairings.offer().unwrap();
    let claim = w
        .pairings
        .claim(&offer.code, "iPhone, Safari", PHONE_KEY)
        .unwrap();
    w.pairings.confirm(&claim.id, scopes).unwrap();
    w.pairings
        .finish(&claim.id, &claim.claim_secret, w.store.as_ref())
        .unwrap()
}

fn signed_in(w: &World, scopes: Scopes) -> (RemoteCaller, DeviceToken) {
    let (_, token) = pair(w, scopes);
    (w.gate.authenticate(PEER, token.expose()).unwrap(), token)
}

#[test]
fn pairing_check_matches_the_v1_browser_vector() {
    #[derive(serde::Deserialize)]
    struct Vector {
        code: String,
        key_hex: String,
        digits: String,
    }
    let vector: Vector =
        serde_json::from_str(include_str!("../fixtures/phone-check-v1.json")).unwrap();
    let key = navak_remote::DeviceKey::from_hex(&vector.key_hex).unwrap();
    assert_eq!(check_code(&vector.code, &key), vector.digits);
}

#[test]
fn pairing_should_issue_a_token_bound_to_the_device() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    let claim = w
        .pairings
        .claim(&offer.code, " iPhone, Safari ", PHONE_KEY)
        .unwrap();

    // Both screens show the same two digits, computed from the code and the phone's key.
    let key = navak_remote::DeviceKey::from_hex(PHONE_KEY).unwrap();
    assert_eq!(claim.check_code, check_code(&offer.code, &key));
    assert_eq!(claim.check_code.len(), 2);
    let open = w.pairings.open();
    assert_eq!(open.len(), 1);
    assert!(matches!(
        &open[0].state,
        PairingState::AwaitingConfirmation { device_name, check_code, .. }
            if device_name == "iPhone, Safari" && *check_code == claim.check_code
    ));

    w.pairings.confirm(&claim.id, Scopes::all()).unwrap();
    let (device, token) = w
        .pairings
        .finish(&claim.id, &claim.claim_secret, w.store.as_ref())
        .unwrap();
    assert_eq!(device.key, key);
    assert_eq!(device.scopes, Scopes::all());
    assert!(device.token_hash.matches(token.expose()));

    let caller = w.gate.authenticate(PEER, token.expose()).unwrap();
    assert_eq!(caller.device, device.id);
    assert_eq!(caller.name, "iPhone, Safari");
}

#[test]
fn the_store_should_keep_only_the_token_hash() {
    let w = world();
    let (device, token) = pair(&w, Scopes::all());
    let stored = w.store.get(&device.id).unwrap().unwrap();
    let json = serde_json::to_string(&stored).unwrap();
    assert!(!json.contains(token.expose()));
    assert!(stored.token_hash.matches(token.expose()));
    // The journal never holds the token either.
    let journal = serde_json::to_string(&w.audit.entries()).unwrap();
    assert!(!journal.contains(token.expose()));
}

#[test]
fn a_pairing_code_should_work_once() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    w.pairings.claim(&offer.code, "phone", PHONE_KEY).unwrap();
    assert_eq!(
        w.pairings
            .claim(&offer.code, "attacker", PHONE_KEY)
            .unwrap_err(),
        PairingError::UnknownCode
    );
}

#[test]
fn a_pairing_code_should_expire() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    w.clock.advance(5 * MINUTE);
    assert_eq!(
        w.pairings
            .claim(&offer.code, "phone", PHONE_KEY)
            .unwrap_err(),
        PairingError::Expired
    );
    // Expired is final: the code does not come back.
    assert_eq!(
        w.pairings
            .claim(&offer.code, "phone", PHONE_KEY)
            .unwrap_err(),
        PairingError::UnknownCode
    );
}

#[test]
fn a_confirmed_pairing_should_expire_if_not_finished() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    let claim = w.pairings.claim(&offer.code, "phone", PHONE_KEY).unwrap();
    w.pairings.confirm(&claim.id, Scopes::all()).unwrap();
    w.clock.advance(5 * MINUTE);
    assert_eq!(
        w.pairings
            .finish(&claim.id, &claim.claim_secret, w.store.as_ref())
            .unwrap_err(),
        PairingError::Expired
    );
    assert!(w.store.list().unwrap().is_empty());
}

#[test]
fn no_token_should_be_issued_without_confirmation_on_the_machine() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    let claim = w.pairings.claim(&offer.code, "phone", PHONE_KEY).unwrap();
    let err = w
        .pairings
        .finish(&claim.id, &claim.claim_secret, w.store.as_ref())
        .unwrap_err();
    assert!(matches!(
        err,
        PairingError::WrongState {
            state: "awaiting_confirmation",
            ..
        }
    ));
    assert!(w.store.list().unwrap().is_empty());
    assert!(matches!(
        w.pairings.status(&claim.id, &claim.claim_secret),
        Some(PairingState::AwaitingConfirmation { .. })
    ));
}

#[test]
fn a_refused_pairing_should_issue_nothing() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    let claim = w.pairings.claim(&offer.code, "phone", PHONE_KEY).unwrap();
    w.pairings.refuse(&claim.id).unwrap();
    assert_eq!(
        w.pairings
            .finish(&claim.id, &claim.claim_secret, w.store.as_ref())
            .unwrap_err(),
        PairingError::Refused
    );
    assert_eq!(
        w.pairings.confirm(&claim.id, Scopes::all()).unwrap_err(),
        PairingError::Refused
    );
    assert!(w.store.list().unwrap().is_empty());
}

#[test]
fn only_the_phone_that_claimed_should_finish_and_only_once() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    let claim = w.pairings.claim(&offer.code, "phone", PHONE_KEY).unwrap();
    w.pairings.confirm(&claim.id, Scopes::all()).unwrap();
    assert_eq!(
        w.pairings
            .finish(&claim.id, "0".repeat(64).as_str(), w.store.as_ref())
            .unwrap_err(),
        PairingError::BadClaimSecret
    );
    w.pairings
        .finish(&claim.id, &claim.claim_secret, w.store.as_ref())
        .unwrap();
    assert!(
        w.pairings
            .finish(&claim.id, &claim.claim_secret, w.store.as_ref())
            .is_err()
    );
    assert_eq!(w.store.list().unwrap().len(), 1);
}

#[test]
fn guessing_pairing_codes_should_lock_pairing() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    for _ in 0..5 {
        assert_eq!(
            w.pairings
                .claim(&"0".repeat(32), "x", PHONE_KEY)
                .unwrap_err(),
            PairingError::UnknownCode
        );
    }
    // Even the right code is refused while locked.
    assert!(matches!(
        w.pairings.claim(&offer.code, "phone", PHONE_KEY),
        Err(PairingError::Locked { .. })
    ));
}

#[test]
fn bad_pairing_input_should_not_use_up_the_code() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    assert_eq!(
        w.pairings.claim(&offer.code, "  ", PHONE_KEY).unwrap_err(),
        PairingError::Invalid("device name")
    );
    assert_eq!(
        w.pairings.claim(&offer.code, "phone", "abcd").unwrap_err(),
        PairingError::Invalid("device key")
    );
    w.pairings.claim(&offer.code, "phone", PHONE_KEY).unwrap();
}

#[test]
fn open_pairings_should_be_limited() {
    let w = world();
    for _ in 0..4 {
        w.pairings.offer().unwrap();
    }
    assert_eq!(w.pairings.offer().unwrap_err(), PairingError::TooMany);
    w.clock.advance(5 * MINUTE);
    w.pairings.offer().unwrap();
}

#[test]
fn the_qr_link_should_carry_the_offer_code() {
    let w = world();
    let offer = w.pairings.offer().unwrap();
    let link = PairingLink::new("https://box.example.ts.net", &offer).unwrap();
    assert!(link.as_str().ends_with(&format!("#c={}", offer.code)));
    assert!(link.to_qr().unwrap().width() >= 21);
}

#[test]
fn a_revoked_device_should_be_refused() {
    let w = world();
    let (device, token) = pair(&w, Scopes::all());
    let caller = w.gate.authenticate(PEER, token.expose()).unwrap();

    assert!(w.gate.revoke(&device.id).unwrap());
    assert_eq!(*w.port.closed.lock().unwrap(), vec![device.id.clone()]);

    // A new connection is refused...
    assert_eq!(
        w.gate.authenticate(PEER, token.expose()).unwrap_err(),
        AuthError::Revoked
    );
    // ...and so is the next call on a connection opened before the revocation.
    assert_eq!(
        w.gate
            .authorize(&caller, "sessions.list", None)
            .unwrap_err(),
        Forbidden::NoLongerAuthorized
    );
    let revoked = w
        .audit
        .for_device(&device.id)
        .into_iter()
        .any(|e| e.action == AuditAction::Revoked);
    assert!(revoked);
}

#[test]
fn revoke_all_should_refuse_every_device() {
    let w = world();
    let (_, a) = pair(&w, Scopes::all());
    let (_, b) = pair(&w, Scopes::all());
    assert_eq!(w.gate.revoke_all().unwrap(), 2);
    assert_eq!(w.port.all.load(Ordering::SeqCst), 1);
    for token in [a, b] {
        assert_eq!(
            w.gate.authenticate(PEER, token.expose()).unwrap_err(),
            AuthError::Revoked
        );
    }
}

#[test]
fn an_idle_token_should_die_after_30_days() {
    let w = world();
    let (_, token) = pair(&w, Scopes::all());
    w.clock.advance(30 * DAY);
    w.gate.authenticate(PEER, token.expose()).unwrap();
    w.clock.advance(30 * DAY + 1);
    assert_eq!(
        w.gate.authenticate(PEER, token.expose()).unwrap_err(),
        AuthError::Idle
    );
}

#[test]
fn wrong_tokens_should_lock_the_peer() {
    let w = world();
    let (_, token) = pair(&w, Scopes::all());
    for i in 0..5u8 {
        let wrong = format!("{:064x}", u64::from(i) + 1);
        assert_eq!(
            w.gate.authenticate(PEER, &wrong).unwrap_err(),
            AuthError::UnknownToken
        );
    }
    assert!(matches!(
        w.gate.authenticate(PEER, token.expose()),
        Err(AuthError::Locked { .. })
    ));
    // Another peer is not locked out by this one.
    w.gate.authenticate("100.64.0.8", token.expose()).unwrap();
    w.clock.advance(15 * MINUTE);
    w.gate.authenticate(PEER, token.expose()).unwrap();
}

#[test]
fn malformed_tokens_should_be_refused_before_lookup() {
    let w = world();
    let (_, token) = pair(&w, Scopes::all());
    for bad in [
        "",
        "abc",
        &token.expose().to_uppercase(),
        &format!("{} ", token.expose()),
    ] {
        assert_eq!(
            w.gate.authenticate("other", bad).unwrap_err(),
            AuthError::Malformed
        );
    }
}

#[test]
fn a_method_off_the_list_should_be_refused_before_its_params_are_parsed() {
    let w = world();
    let (caller, _) = signed_in(&w, Scopes::all());
    // Params that no parser would accept: a refusal by name never looks at them.
    let garbage = Some("{{{ not json at all");
    for method in [
        "engine.shutdown",
        "mcp.secret.set",
        "sessions.configure",
        "rules.save",
    ] {
        assert_eq!(
            w.gate.authorize(&caller, method, garbage).unwrap_err(),
            Forbidden::Method(method.to_owned()),
        );
    }
    // The same garbage on a method that is checked gets a parameter refusal instead,
    // which shows the order: name first, then parameters.
    assert!(matches!(
        w.gate.authorize(&caller, "requests.answer", garbage),
        Err(Forbidden::Params { .. })
    ));
}

#[test]
fn remote_origins_enforce_the_method_policy_for_every_scope_set() {
    for mask in 0..(1usize << Scope::ALL.len()) {
        let scopes = Scope::ALL
            .into_iter()
            .enumerate()
            .filter_map(|(index, scope)| (mask & (1 << index) != 0).then_some(scope))
            .collect::<Scopes>();
        let w = world();
        let (caller, _) = signed_in(&w, scopes.clone());
        let origin = caller.client_kind();
        assert_eq!(
            origin,
            navak_ipc::ClientKind::Remote {
                device: caller.device.as_str(),
                scopes: &scopes,
            }
        );
        assert!(!origin.permits_device_response("another-device", None));
        assert!(
            !navak_ipc::ClientKind::Local.permits_device_response(caller.device.as_str(), None)
        );
        for (method, params) in [
            (
                "mcp.secret.set",
                Some(r#"{"server":"fixture","name":"FIXTURE","value":"sample"}"#),
            ),
            ("engine.shutdown", None),
            (
                "sessions.configure",
                Some(r#"{"id":"fixture","permission_mode":"bypassPermissions"}"#),
            ),
            ("engine.future_method", None),
        ] {
            let error = w.gate.authorize(&caller, method, params).unwrap_err();
            assert_eq!(error.code(), "forbidden", "{method}, mask {mask}");
            assert_eq!(error, Forbidden::Method(method.into()));
        }
        let read = scopes.contains(Scope::Read);
        assert_eq!(
            origin.permits_device_response(caller.device.as_str(), Some(Scope::Read)),
            read
        );
        for method in ["sessions.list", "sessions.transcript"] {
            let permitted = w.gate.authorize(&caller, method, None);
            if read {
                permitted.unwrap();
            } else {
                assert!(matches!(
                    permitted,
                    Err(Forbidden::Scope { scope: "read", .. })
                ));
            }
        }
    }
}

#[test]
fn scopes_should_limit_what_a_device_calls() {
    let w = world();
    let (reader, _) = signed_in(&w, [Scope::Read].into_iter().collect());
    w.gate
        .authorize(&reader, "sessions.transcript", None)
        .unwrap();
    assert!(matches!(
        w.gate
            .authorize(&reader, "sessions.send", Some(r#"{"id":"s","text":"hi"}"#)),
        Err(Forbidden::Scope { .. })
    ));
    assert!(matches!(
        w.gate.authorize(
            &reader,
            "requests.answer",
            Some(r#"{"request_id":"r","decision":"allow_once"}"#)
        ),
        Err(Forbidden::Scope { .. })
    ));
}

#[test]
fn phone_send_journals_one_decision_for_read_and_send_together() {
    let w = world();
    let (caller, _) = signed_in(&w, [Scope::Send].into_iter().collect());
    let text = Some(r#"{"id":"s","text":"hi"}"#);
    assert!(matches!(
        w.gate.authorize_phone_send(&caller, text),
        Err(Forbidden::Scope { scope: "read", .. })
    ));
    let calls: Vec<_> = w
        .audit
        .for_device(&caller.device)
        .into_iter()
        .filter(|e| matches!(&e.action, AuditAction::Call {method} if method == "sessions.send"))
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].outcome,
        navak_remote::AuditOutcome::Refused {
            reason: "forbidden".into()
        }
    );
    assert!(w.gate.authorize(&caller, "sessions.send", text).is_ok());
}

#[test]
fn calls_should_be_rate_limited_per_device() {
    let w = world();
    let (caller, _) = signed_in(&w, Scopes::all());
    for _ in 0..30 {
        w.gate.authorize(&caller, "sessions.list", None).unwrap();
    }
    assert!(matches!(
        w.gate.authorize(&caller, "sessions.list", None),
        Err(Forbidden::RateLimited { .. })
    ));
    w.clock.advance(10_000);
    w.gate.authorize(&caller, "sessions.list", None).unwrap();
}

#[test]
fn the_journal_should_hold_actions_but_not_message_text() {
    let w = world();
    let (caller, _) = signed_in(&w, Scopes::all());
    let text = "deploy with password hunter2-very-private";
    let params = format!(r#"{{"id":"s1","text":"{text}"}}"#);
    w.gate
        .authorize(&caller, "sessions.send", Some(&params))
        .unwrap();
    let _ = w.gate.authorize(&caller, "engine.shutdown", Some(&params));
    let _ = w
        .gate
        .authorize(&caller, "drop table; hunter2", Some(&params));

    let entries = w.audit.for_device(&caller.device);
    let calls: Vec<_> = entries
        .iter()
        .filter_map(|e| match &e.action {
            AuditAction::Call { method } => Some((method.as_str(), e.outcome.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].0, "sessions.send");
    assert_eq!(calls[1].0, "engine.shutdown");
    assert_eq!(calls[2].0, "other");
    assert!(matches!(
        calls[1].1,
        navak_remote::AuditOutcome::Refused { .. }
    ));

    let journal = serde_json::to_string(&w.audit.entries()).unwrap();
    assert!(!journal.contains("hunter2"));
    assert!(!journal.contains("s1"));
}

#[test]
fn reads_should_not_flood_the_journal() {
    let w = world();
    let (caller, _) = signed_in(&w, Scopes::all());
    let before = w.audit.entries().len();
    for _ in 0..10 {
        w.gate.authorize(&caller, "sessions.list", None).unwrap();
    }
    assert_eq!(w.audit.entries().len(), before);
}

fn decide(id: &str, decision: &str) -> String {
    format!(
        r#"{{"id":"{id}","decision":"{decision}","operation_id":"op-1","expected_revision":1}}"#
    )
}

#[test]
fn a_high_risk_outbox_entry_should_not_be_approved_from_a_device() {
    let w = world();
    let (caller, _) = signed_in(&w, Scopes::all());
    w.risks.set("mail-1", Risk::High);
    let err = w
        .gate
        .authorize(&caller, "outbox.decide", Some(&decide("mail-1", "approve")))
        .unwrap_err();
    assert!(matches!(err, Forbidden::Params { .. }), "{err:?}");
    assert_eq!(err.code(), "forbidden");
    // The refusal is journaled like any other.
    let refused = w.audit.for_device(&caller.device).into_iter().any(|e| {
        matches!(&e.action, AuditAction::Call { method } if method == "outbox.decide")
            && matches!(e.outcome, navak_remote::AuditOutcome::Refused { .. })
    });
    assert!(refused);
}

#[test]
fn a_high_risk_outbox_entry_may_be_rejected_from_a_device() {
    let w = world();
    let (caller, _) = signed_in(&w, Scopes::all());
    w.risks.set("mail-1", Risk::High);
    w.gate
        .authorize(&caller, "outbox.decide", Some(&decide("mail-1", "reject")))
        .unwrap();
}

#[test]
fn a_low_risk_outbox_entry_may_be_approved_from_a_device() {
    let w = world();
    let (caller, _) = signed_in(&w, Scopes::all());
    w.risks.set("push-1", Risk::Low);
    w.gate
        .authorize(&caller, "outbox.decide", Some(&decide("push-1", "approve")))
        .unwrap();
}

#[test]
fn an_outbox_entry_of_unknown_risk_should_not_be_approved_from_a_device() {
    let w = world();
    let (caller, _) = signed_in(&w, Scopes::all());
    // Never classified, or the lookup failed: the gate assumes the worst.
    assert!(matches!(
        w.gate
            .authorize(&caller, "outbox.decide", Some(&decide("ghost", "approve"))),
        Err(Forbidden::Params { .. })
    ));
    // An entry that left the outbox is unknown again.
    w.risks.set("push-1", Risk::Low);
    w.risks.remove("push-1");
    assert!(matches!(
        w.gate
            .authorize(&caller, "outbox.decide", Some(&decide("push-1", "approve"))),
        Err(Forbidden::Params { .. })
    ));
    // Rejecting stays possible.
    w.gate
        .authorize(&caller, "outbox.decide", Some(&decide("ghost", "reject")))
        .unwrap();
}

#[test]
fn an_outbox_decision_the_gate_cannot_read_should_be_refused() {
    let w = world();
    let (caller, _) = signed_in(&w, Scopes::all());
    w.risks.set("push-1", Risk::Low);
    for bad in [
        r#"{"decision":"approve","operation_id":"op"}"#,
        r#"{"id":7,"decision":"approve","operation_id":"op"}"#,
        r#"{"id":"push-1","operation_id":"op"}"#,
        r#"{"id":"push-1","decision":"send","operation_id":"op"}"#,
        r#"["push-1","approve"]"#,
        "not json",
    ] {
        assert!(
            matches!(
                w.gate.authorize(&caller, "outbox.decide", Some(bad)),
                Err(Forbidden::Params { .. })
            ),
            "{bad} should be refused"
        );
    }
    assert!(matches!(
        w.gate.authorize(&caller, "outbox.decide", None),
        Err(Forbidden::Params { .. })
    ));
}
