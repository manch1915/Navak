//! Simulated transport with genuine signatures, ephemeral Windows credentials and two durable homes.
use super::super::owner::Decision;
use super::*;
use navak_core::appearance::UiTheme;
use navak_ipc::{ThemePeerRequest as Request, ThemePeerState};
use navak_remote::theme_peer::Card;

#[derive(Clone, Copy)]
struct Owner;
impl Decision for Owner {
    fn supports_colors(&self) -> bool {
        true
    }
    fn connection_id(&self) -> u64 {
        7
    }
    fn desktop_pid(&self) -> Option<u32> {
        Some(7)
    }
    fn if_registered_desktop<T>(&self, pid: u32, commit: impl FnOnce() -> T) -> Option<T> {
        (pid == 7).then(commit)
    }
}

struct Home {
    _dir: tempfile::TempDir,
    binding: Binding,
    card: Card,
    dbpath: PathBuf,
    prefix: String,
    targets: Vec<String>,
}
impl Home {
    fn new(origin: &str, prefix: &str) -> Self {
        Self::with_scope(origin, prefix, false)
    }
    fn with_scope(origin: &str, prefix: &str, colors: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let dbpath = dir.path().join("navak.db");
        let db = Store::open(&dbpath).unwrap();
        let machine = db
            .call_blocking(|db| Ok(db.installation_id().clone()))
            .unwrap();
        let file = theme::appearance_path(dir.path());
        let service = ThemePeers::new(db, machine, file, Some(prefix));
        service.recover().unwrap();
        let binding = service.bind(origin, CancellationToken::new());
        let control = service
            .decide(
                if colors {
                    Request::OfferColors {
                        origin: origin.into(),
                    }
                } else {
                    Request::Offer {
                        origin: origin.into(),
                    }
                },
                Owner,
            )
            .unwrap();
        let card = serde_json::from_str(&control.offer.unwrap().card).unwrap();
        Self {
            _dir: dir,
            binding,
            card,
            dbpath,
            prefix: prefix.into(),
            targets: vec![],
        }
    }
    fn decide(&self, request: Request) -> ThemePeerState {
        self.binding.service.decide(request, Owner).unwrap()
    }
    fn approve(&mut self, peer: &Card) -> String {
        let offer = self.card.key.clone();
        let card = serde_json::to_string(peer).unwrap();
        let link = self
            .decide(Request::Preview {
                offer: offer.clone(),
                card: card.clone(),
            })
            .preview
            .unwrap()
            .link;
        self.targets.push(self.binding.service.target(&link));
        self.decide(Request::Confirm {
            offer,
            card,
            link: link.clone(),
        });
        link
    }
    fn revoke(&self, link: &str) {
        self.decide(Request::Revoke { link: link.into() });
    }
    fn spawn_http(&self, socket: tokio::net::TcpListener) -> tokio::task::JoinHandle<()> {
        let devices = crate::devices::Devices::new(
            self.binding.service.0.db.clone(),
            Arc::new(navak_remote::SocketConnections::default()),
        )
        .with_theme_peers(self.binding.service.clone());
        let pairing = devices.activate_pairing(&self.card.origin).unwrap();
        tokio::spawn(crate::remote_http::serve(
            socket,
            self.card.origin.clone(),
            devices,
            pairing,
            Some(self.binding.clone()),
            self.binding.stop.clone(),
        ))
    }
    fn spawn_poller(&self, client: Client) -> tokio::task::JoinHandle<()> {
        let binding = self.binding.clone();
        tokio::spawn(async move { binding.poll_with(client).await })
    }
    fn restart(&mut self) {
        self.binding.close();
        let db = Store::open(&self.dbpath).unwrap();
        let service = ThemePeers::new(
            db,
            MachineId(self.card.installation.clone()),
            self.binding.service.0.file.clone(),
            Some(&self.prefix),
        );
        service.recover().unwrap();
        self.binding = service.bind(&self.card.origin, CancellationToken::new());
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        for target in &self.targets {
            let _ = credential::delete(target);
        }
    }
}

#[test]
fn only_two_live_approvals_can_apply_a_signed_snapshot_and_revocation_stops_a_late_reply() {
    let prefix = format!("NavakTest/theme-peer-{}", uuid::Uuid::new_v4());
    let mut a = Home::new("https://a.test", &prefix);
    let mut b = Home::new("https://b.test", &prefix);
    let link = a.approve(&b.card);
    let first = a.binding.prepare(&link).unwrap().unwrap();
    assert_eq!(
        b.binding.publish(first.request.clone()).unwrap_err(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(b.approve(&a.card), link);
    assert_ne!(a.targets, b.targets);
    let file = &b.binding.service.0.file;
    theme::edit(
        file,
        theme::LookEdit {
            theme: Some(UiTheme::Light),
            ..Default::default()
        },
        now(),
    )
    .unwrap();
    let mut fake = first.request.clone();
    fake.seq = i64::MAX;
    assert_eq!(b.binding.publish(fake).unwrap_err(), StatusCode::FORBIDDEN);
    let reply = b.binding.publish(first.request.clone()).unwrap();
    assert_eq!(
        b.binding.publish(first.request.clone()).unwrap_err(),
        StatusCode::CONFLICT
    );
    let mut altered = reply.clone();
    altered.current.as_mut().unwrap().theme = UiTheme::Dark;
    assert_eq!(a.binding.apply(&first, altered), Phase::Unavailable);
    assert!(!a.binding.service.0.file.exists());
    assert_eq!(a.binding.apply(&first, reply), Phase::Connected);
    assert_eq!(
        theme::exchange(
            &a.binding.service.0.file,
            &a.binding.service.0.machine,
            None,
            now()
        )
        .unwrap()
        .unwrap()
        .theme,
        UiTheme::Light
    );

    a.restart();
    b.restart();
    let next = a.binding.prepare(&link).unwrap().unwrap();
    assert!(next.request.seq > first.request.seq);
    assert_eq!(
        b.binding.publish(first.request).unwrap_err(),
        StatusCode::CONFLICT
    );
    theme::edit(
        &b.binding.service.0.file,
        theme::LookEdit {
            theme: Some(UiTheme::Dark),
            ..Default::default()
        },
        now(),
    )
    .unwrap();
    let late = b.binding.publish(next.request.clone()).unwrap();
    let before = std::fs::read(&a.binding.service.0.file).unwrap();
    a.revoke(&link);
    assert_eq!(a.binding.apply(&next, late), Phase::Unavailable);
    assert_eq!(std::fs::read(&a.binding.service.0.file).unwrap(), before);
    credential::delete(&b.targets[0]).unwrap();
    assert_eq!(
        b.binding.publish(next.request).unwrap_err(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[derive(Clone)]
struct Legacy;
impl Decision for Legacy {
    fn desktop_pid(&self) -> Option<u32> {
        Some(7)
    }
    fn connection_id(&self) -> u64 {
        7
    }
    fn if_registered_desktop<T>(&self, pid: u32, op: impl FnOnce() -> T) -> Option<T> {
        (pid == 7).then(op)
    }
}

#[test]
fn colour_consent_requires_both_matching_cards_and_an_aware_desktop() {
    let prefix = format!("NavakTest/colour-consent-{}", uuid::Uuid::new_v4());
    let mut a = Home::with_scope("https://a.test", &prefix, true);
    let mut b = Home::with_scope("https://b.test", &prefix, true);
    let old = Home::new("https://c.test", &prefix);
    let request = |peer: &Card| Request::Preview {
        offer: a.card.key.clone(),
        card: serde_json::to_string(peer).unwrap(),
    };
    let service = &a.binding.service;
    assert_eq!(
        service.decide(request(&old.card), Owner).unwrap_err().code,
        ErrorCode::UnsupportedVersion
    );
    assert_eq!(
        service.decide(request(&b.card), Legacy).unwrap_err().code,
        ErrorCode::UnsupportedVersion
    );
    assert!(
        service
            .decide(Request::Status, Legacy)
            .unwrap()
            .offer
            .is_none()
    );
    let preview = a.decide(request(&b.card)).preview.unwrap();
    assert!(preview.colors);
    let confirm = Request::Confirm {
        offer: a.card.key.clone(),
        card: serde_json::to_string(&b.card).unwrap(),
        link: preview.link,
    };
    assert_eq!(
        service.decide(confirm, Legacy).unwrap_err().code,
        ErrorCode::UnsupportedVersion
    );
    assert!(a.decide(Request::Status).peers.is_empty());
    let link = a.approve(&b.card);
    assert_eq!(link, b.approve(&a.card));
    assert!(a.decide(Request::Status).peers[0].peer.colors);
    assert!(
        a.binding
            .service
            .decide(Request::Status, Legacy)
            .unwrap()
            .peers
            .is_empty()
    );
}

#[test]
fn legacy_owner_revokes_only_the_exact_active_colour_grant() {
    let prefix = format!("NavakTest/legacy-revoke-{}", uuid::Uuid::new_v4());
    let mut a = Home::with_scope("https://a.test", &prefix, true);
    let mut b = Home::with_scope("https://b.test", &prefix, true);
    let service = a.binding.service.clone();
    let offer = |home: &Home| Request::OfferColors {
        origin: home.card.origin.clone(),
    };
    let first = a.approve(&b.card);
    assert_eq!(b.approve(&a.card), first);
    assert_eq!(
        service.decide(offer(&a), Legacy).unwrap_err().code,
        ErrorCode::UnsupportedVersion
    );
    assert!(a.decide(Request::Status).offer.is_none());
    assert!(
        service
            .decide(Request::Status, Legacy)
            .unwrap()
            .peers
            .is_empty()
    );
    let revoke_first = || Request::Revoke {
        link: first.clone(),
    };
    service.decide(revoke_first(), Legacy).unwrap();
    assert!(a.decide(Request::Status).peers.is_empty());
    b.revoke(&first);

    for home in [&mut a, &mut b] {
        let invitation = home.decide(offer(home)).offer.unwrap();
        home.card = serde_json::from_str(&invitation.card).unwrap();
    }
    let card = serde_json::to_string(&b.card).unwrap();
    let pending = a.card.key.clone();
    let preview = a
        .decide(Request::Preview {
            offer: pending.clone(),
            card: card.clone(),
        })
        .preview
        .unwrap();
    assert_eq!(
        service
            .decide(
                Request::Confirm {
                    offer: pending,
                    card,
                    link: preview.link
                },
                Legacy
            )
            .unwrap_err()
            .code,
        ErrorCode::UnsupportedVersion
    );
    assert!(a.decide(Request::Status).peers.is_empty());
    let fresh = a.approve(&b.card);
    assert_eq!(b.approve(&a.card), fresh);
    assert_ne!(fresh, first);
    assert_eq!(
        service.decide(revoke_first(), Legacy).unwrap_err().code,
        ErrorCode::Conflict
    );
    let peers = a.decide(Request::Status).peers;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].peer.link, fresh);
    assert!(peers[0].peer.colors);
}

#[test]
fn loss_of_the_owner_at_commit_rolls_back_the_grant_and_expiry_drops_the_pending_key() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Clone)]
    struct Lost(Arc<AtomicUsize>);
    impl Decision for Lost {
        fn desktop_pid(&self) -> Option<u32> {
            Some(7)
        }
        fn connection_id(&self) -> u64 {
            7
        }
        fn if_registered_desktop<T>(&self, _: u32, op: impl FnOnce() -> T) -> Option<T> {
            (self.0.fetch_add(1, Ordering::SeqCst) == 0).then(op)
        }
    }
    let prefix = format!("NavakTest/theme-lease-{}", uuid::Uuid::new_v4());
    let mut a = Home::new("https://a.test", &prefix);
    let b = Home::new("https://b.test", &prefix);
    let offer = a.card.key.clone();
    let card = serde_json::to_string(&b.card).unwrap();
    let link = a
        .decide(Request::Preview {
            offer: offer.clone(),
            card: card.clone(),
        })
        .preview
        .unwrap()
        .link;
    let service = &a.binding.service;
    let target = service.target(&link);
    a.targets.push(target.clone());
    assert!(credential::read(&target).unwrap().is_none());
    let error = service
        .decide(
            Request::Confirm { offer, card, link },
            Lost(Arc::new(AtomicUsize::new(0))),
        )
        .unwrap_err();
    assert_eq!(
        error.code,
        navak_ipc::roles::forbidden("sync.theme_peer").code
    );
    assert!(credential::read(&target).unwrap().is_none());
    assert!(a.decide(Request::Status).peers.is_empty());
    service.lock().pending.as_mut().unwrap().card.expires_at = now();
    assert!(a.decide(Request::Status).offer.is_none());
    let replacement = a
        .decide(Request::Offer {
            origin: a.card.origin.clone(),
        })
        .offer
        .unwrap();
    assert_ne!(replacement.id, a.card.key);
}

#[test]
fn restart_removes_only_a_recorded_uncommitted_key_in_this_installation() {
    let prefix = format!("NavakTest/theme-recovery-{}", uuid::Uuid::new_v4());
    let mut local = Home::new("https://a.test", &prefix);
    let mut other = Home::new("https://b.test", &prefix);
    let id = "da".repeat(32);
    let local_target = local.binding.service.target(&id);
    let other_target = other.binding.service.target(&id);
    local.targets.push(local_target.clone());
    other.targets.push(other_target.clone());
    assert!(
        local
            .binding
            .service
            .0
            .db
            .call_blocking(move |db| db.prepare_theme_key(&id))
            .unwrap()
    );
    // Stop after staging the private material, before the approval transaction commits.
    credential::write(&local_target, &Secret::new(vec![1; 32])).unwrap();
    credential::write(&other_target, &Secret::new(vec![2; 32])).unwrap();
    local.restart();
    assert!(credential::read(&local_target).unwrap().is_none());
    assert!(credential::read(&other_target).unwrap().is_some());
    assert!(local.decide(Request::Status).peers.is_empty());
    assert!(
        local
            .binding
            .service
            .0
            .db
            .call_blocking(|db| db.pending_theme_keys())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn forwarding_across_two_approved_links_preserves_the_original_machine_stamp() {
    let prefix = format!("NavakTest/theme-relay-{}", uuid::Uuid::new_v4());
    let mut a = Home::new("https://a.test", &prefix);
    let mut b = Home::new("https://b.test", &prefix);
    let mut c = Home::new("https://c.test", &prefix);
    let ab = a.approve(&b.card);
    assert_eq!(b.approve(&a.card), ab);
    theme::edit(
        &a.binding.service.0.file,
        theme::LookEdit {
            theme: Some(UiTheme::Light),
            ..Default::default()
        },
        now(),
    )
    .unwrap();
    let read = b.binding.prepare(&ab).unwrap().unwrap();
    let published = a.binding.publish(read.request.clone()).unwrap();
    let original = published.current.unwrap();
    assert_eq!(b.binding.apply(&read, published), Phase::Connected);

    let next = b
        .decide(Request::Offer {
            origin: b.card.origin.clone(),
        })
        .offer
        .unwrap();
    b.card = serde_json::from_str(&next.card).unwrap();
    let bc = b.approve(&c.card);
    assert_eq!(c.approve(&b.card), bc);
    let read = c.binding.prepare(&bc).unwrap().unwrap();
    let relayed = b.binding.publish(read.request.clone()).unwrap();
    assert!(relayed.verified(&b.card, &c.card, &read.request));
    assert_eq!(relayed.current, Some(original));
    assert_eq!(original.stamp.machine.to_string(), a.card.installation);
    assert_eq!(c.binding.apply(&read, relayed), Phase::Connected);
    assert_eq!(c.decide(Request::Status).peers.len(), 1);
}

#[tokio::test]
async fn a_phone_only_listener_parks_through_long_idle_and_wakes_for_an_offer_or_grant() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;
    let prefix = format!("NavakTest/theme-idle-{}", uuid::Uuid::new_v4());
    let mut a = Home::new("https://a.test", &prefix);
    let b = Home::new("https://b.test", &prefix);
    a.decide(Request::Cancel {
        offer: a.card.key.clone(),
    });
    let builds = Arc::new(AtomicUsize::new(0));
    let counter = builds.clone();
    let (tx, mut parked) = mpsc::unbounded_channel();
    let binding = a.binding.clone();
    let worker = tokio::spawn(async move {
        binding
            .run(
                move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    None
                },
                move |deadline| {
                    let _ = tx.send(deadline);
                },
            )
            .await;
    });

    assert_eq!(parked.recv().await, Some(None));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(12 * 60 * 60)).await;
    assert!(matches!(
        parked.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    tokio::time::resume();
    assert_eq!(builds.load(Ordering::SeqCst), 0);
    assert!(
        a.binding.next_wake(&[], true).is_some(),
        "a failed bank must be retried"
    );

    let offer = a
        .decide(Request::Offer {
            origin: a.card.origin.clone(),
        })
        .offer
        .unwrap();
    assert!(parked.recv().await.unwrap().is_some());
    // A short deadline lets the real expiration path run with no further owner action.
    a.binding
        .service
        .lock()
        .pending
        .as_mut()
        .unwrap()
        .card
        .expires_at = now() + 150;
    a.binding.service.0.wake.send_replace(());
    let expiry = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if parked.recv().await.unwrap().is_none() {
                break;
            }
        }
    })
    .await;
    assert!(expiry.is_ok());
    assert!(a.binding.service.lock().pending.is_none());
    assert_eq!(builds.load(Ordering::SeqCst), 0);

    let fresh = a
        .decide(Request::Offer {
            origin: a.card.origin.clone(),
        })
        .offer
        .unwrap();
    assert_ne!(fresh.id, offer.id);
    a.card = serde_json::from_str(&fresh.card).unwrap();
    assert!(parked.recv().await.unwrap().is_some());
    let link = a.approve(&b.card);
    assert!(
        parked.recv().await.unwrap().is_some(),
        "a temporary client error schedules its next attempt"
    );
    assert_eq!(builds.load(Ordering::SeqCst), 1);
    assert_eq!(a.decide(Request::Status).peers[0].phase, Phase::Unavailable);
    a.revoke(&link);
    assert_eq!(parked.recv().await, Some(None));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(24 * 60 * 60)).await;
    assert!(matches!(
        parked.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(builds.load(Ordering::SeqCst), 1);
    tokio::time::resume();
    a.binding.close();
    worker.await.unwrap();
}

#[path = "tests/two_installations.rs"]
mod two_installations;
