use super::*;
use navak_remote::{DeviceStore, ManualClock};

const ORIGIN: &str = "https://box.test";

struct Fixture {
    service: PairingService,
    listener: Arc<PairingListener>,
    clock: ManualClock,
    store: Store,
}

impl Fixture {
    fn new() -> Self {
        let clock = ManualClock::new(1_000);
        let store = Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap();
        let service = PairingService::new(Arc::new(clock.clone()));
        let listener = service.activate(ORIGIN, store.clone()).unwrap();
        Self {
            service,
            listener,
            clock,
            store,
        }
    }

    fn offer(&self) -> PairingOffered {
        self.service.lock().as_ref().unwrap().offer(ORIGIN).unwrap()
    }

    fn claim(&self, offer: &PairingOffered) -> Result<PairingClaim, PairingError> {
        self.listener
            .claim(&offer.code, "Fixture", &"21".repeat(32))
    }

    fn decision(&self) -> PairingConfirm {
        let list = self.service.lock().as_ref().unwrap().list();
        let row = &list.pairings[0];
        let PairingPhase::AwaitingConfirmation {
            key_fingerprint,
            check_code,
            ..
        } = &row.state
        else {
            panic!("expected a pending claim")
        };
        PairingConfirm {
            id: row.id.clone(),
            key_fingerprint: key_fingerprint.clone(),
            check_code: check_code.clone(),
            scopes: vec![PairingScope::Send],
        }
    }

    fn confirm(&self, claim: PairingConfirm) -> Result<(), RpcError> {
        self.service
            .lock()
            .as_ref()
            .unwrap()
            .confirm(claim, || true)
    }
}

#[test]
fn offer_requires_the_exact_origin_of_a_bound_listener() {
    for origin in [
        ORIGIN,
        "https://localhost:8443",
        "https://[::1]:8443",
        "https://192.0.2.1",
    ] {
        assert!(validate_pairing_origin(origin).is_ok(), "{origin}");
    }
    for invalid in [
        "",
        "http://box.test",
        "https://BOX.test",
        "https://user@box.test",
        "https://box.test/",
        "https://box.test:443",
        "https://box.test:65536",
        "https://box.test:0",
        "https://box.test//",
        "https://box.test/pair",
        "https://box.test#c=x",
        "https://box.test?x",
        "https://box..test",
        "https://-box.test",
        "https://box.test\\elsewhere",
        "https://[:::1]",
    ] {
        assert!(validate_pairing_origin(invalid).is_err(), "{invalid}");
    }
    let fx = Fixture::new();
    let guard = fx.service.lock();
    let active = guard.as_ref().unwrap();
    assert_eq!(
        active.offer("https://elsewhere.test").unwrap_err().code,
        ErrorCode::Conflict
    );
    assert!(active.list().pairings.is_empty());
    drop(guard);
    fx.listener.deactivate();
    assert!(matches!(bound(&fx.service.lock()), Err(e) if e.code == ErrorCode::Unavailable));
}

#[test]
fn only_the_offer_contains_the_single_use_qr_and_manual_code() {
    let fx = Fixture::new();
    let offer = fx.offer();
    let qr = navak_remote::QrMatrix::encode(&format!("{ORIGIN}/pair#c={}", offer.code)).unwrap();
    assert_eq!(usize::from(offer.qr_width), qr.width());
    assert_eq!(offer.qr_modules.len(), qr.width() * qr.width());
    assert!(
        offer
            .qr_modules
            .iter()
            .enumerate()
            .all(|(i, dark)| *dark == qr.is_dark(i % qr.width(), i / qr.width()))
    );
    assert!(!format!("{offer:?}").contains(&offer.code));
    let claimed = fx.claim(&offer).unwrap();
    assert_eq!(fx.claim(&offer).unwrap_err(), PairingError::UnknownCode);
    let summary = fx.service.lock().as_ref().unwrap().list();
    assert_eq!(
        serde_json::to_value(summary).unwrap(),
        serde_json::json!({
            "origin": ORIGIN, "pairings": [{"id":offer.id, "expires_at":claimed.expires_at,
                "state":{"state":"awaiting_confirmation","device_name":"Fixture",
                "key_fingerprint": navak_remote::DeviceKey::from_bytes(&[0x21;32]).unwrap().fingerprint(),
                "check_code":claimed.check_code}}]
        })
    );
}

#[test]
fn only_confirmed_scopes_reach_sqlite_and_the_phone_collects_once() {
    let fx = Fixture::new();
    let claim = fx.claim(&fx.offer()).unwrap();
    assert!(matches!(
        fx.listener.finish(&claim.id, &claim.claim_secret),
        Err(PairingError::WrongState { .. })
    ));
    assert!(fx.store.list().unwrap().is_empty());
    let chosen = fx.decision();
    let mut wrong = chosen.clone();
    wrong.key_fingerprint = "changed".into();
    assert!(fx.confirm(wrong).is_err());
    let mut wrong = chosen.clone();
    wrong.check_code = "stale".into();
    assert!(fx.confirm(wrong).is_err());
    assert!(
        fx.service
            .lock()
            .as_ref()
            .unwrap()
            .confirm(chosen.clone(), || false)
            .is_err()
    );
    assert!(matches!(
        fx.listener.status(&claim.id, &claim.claim_secret),
        Some(PairingState::AwaitingConfirmation { .. })
    ));
    fx.confirm(chosen.clone()).unwrap();
    assert!(fx.confirm(chosen).is_err());
    assert!(matches!(
        fx.listener.finish(&claim.id, "wrong"),
        Err(PairingError::BadClaimSecret)
    ));
    let (device, token) = fx.listener.finish(&claim.id, &claim.claim_secret).unwrap();
    let stored = fx.store.get(&device.id).unwrap().unwrap();
    assert_eq!(stored.scopes.iter().collect::<Vec<_>>(), [Scope::Send]);
    assert_eq!(stored.token_hash, token.hash());
    assert!(matches!(
        fx.listener.finish(&claim.id, &claim.claim_secret),
        Err(PairingError::WrongState { .. })
    ));
    assert_eq!(fx.store.list().unwrap().len(), 1);
}

#[test]
fn expired_offers_claims_and_refused_claims_cannot_issue_a_token() {
    let fx = Fixture::new();
    let offer = fx.offer();
    assert_eq!(offer.expires_at, 1_000 + 300_000);
    fx.clock.set(offer.expires_at);
    assert_eq!(fx.claim(&offer).unwrap_err(), PairingError::Expired);
    let claim = fx.claim(&fx.offer()).unwrap();
    let stale = fx.decision();
    fx.clock.set(claim.expires_at);
    assert!(fx.confirm(stale).is_err());
    assert_eq!(
        fx.listener
            .finish(&claim.id, &claim.claim_secret)
            .unwrap_err(),
        PairingError::Expired
    );
    let claim = fx.claim(&fx.offer()).unwrap();
    let stale = fx.decision();
    fx.service
        .lock()
        .as_ref()
        .unwrap()
        .refuse(claim.id.as_str())
        .unwrap();
    assert!(fx.confirm(stale).is_err());
    assert_eq!(
        fx.listener
            .finish(&claim.id, &claim.claim_secret)
            .unwrap_err(),
        PairingError::Refused
    );
    assert!(fx.store.list().unwrap().is_empty());
}

#[test]
fn rebinding_even_to_the_same_origin_invalidates_old_offers_claims_and_confirmations() {
    let fx = Fixture::new();
    let claim = fx.claim(&fx.offer()).unwrap();
    let chosen = fx.decision();
    fx.confirm(chosen.clone()).unwrap();
    let replacement = fx.service.activate(ORIGIN, fx.store.clone()).unwrap();
    fx.listener.deactivate();
    assert_eq!(
        fx.listener
            .finish(&claim.id, &claim.claim_secret)
            .unwrap_err(),
        PairingError::UnknownPairing
    );
    assert!(fx.listener.status(&claim.id, &claim.claim_secret).is_none());
    assert!(replacement.finish(&claim.id, &claim.claim_secret).is_err());
    assert!(fx.confirm(chosen).is_err());
    let new_offer = fx.offer();
    assert!(matches!(
        fx.claim(&new_offer),
        Err(PairingError::UnknownPairing)
    ));
    assert!(
        replacement
            .claim(&new_offer.code, "New", &"32".repeat(32))
            .is_ok()
    );
    assert!(fx.store.list().unwrap().is_empty());
    drop(replacement);
    assert!(fx.service.lock().is_none());
}
