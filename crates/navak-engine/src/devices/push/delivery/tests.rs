use super::*;
use navak_core::model::{AgentKind, NewSession, SessionClass};
use navak_remote::{Device, DeviceKey, DeviceToken, OsEntropy, SocketConnections};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Sink {
    posted: AtomicUsize,
    started: tokio::sync::Notify,
    wait: bool,
    outcome: Delivery,
}
impl Transport for Sink {
    async fn post(&self, p: &Packet) -> Delivery {
        assert_eq!(
            p.endpoint.delivery_url(),
            "https://web.push.apple.com/test-only-notice"
        );
        assert!(p.authorization.starts_with("vapid t="));
        assert_eq!(
            p.body.len(),
            86 + navak_remote::push::WAITING_NOTICE.len() + 17
        );
        self.posted.fetch_add(1, Ordering::Relaxed);
        self.started.notify_one();
        if self.wait {
            std::future::pending::<()>().await;
        }
        self.outcome
    }
}

#[tokio::test]
async fn delivery_rechecks_the_request_device_and_subscription_and_cancels_on_revoke() {
    let prefix = format!("NavakTest/notice-delivery-{}", uuid::Uuid::new_v4());
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for target in credential::list(&self.0).unwrap_or_default() {
                let _ = credential::delete(&target);
            }
        }
    }
    let _cleanup = Cleanup(prefix.clone());
    let db = Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap();
    let device = DeviceId::generate(&OsEntropy).unwrap();
    let token = DeviceToken::generate(&OsEntropy).unwrap();
    let now = SystemClock.now();
    db.insert(Device {
        id: device.clone(),
        name: "test receiver".into(),
        key: DeviceKey::from_bytes(&[7; 32]).unwrap(),
        token_hash: token.hash(),
        scopes: [Scope::Read].into_iter().collect(),
        created_at: now,
        last_seen_at: now,
        revoked_at: None,
    })
    .unwrap();
    let project = tempfile::Builder::new()
        .prefix("push-project-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap();
    std::fs::create_dir(project.path().join(".git")).unwrap();
    let cwd = project.path().display().to_string();
    let session = db
        .call_blocking(move |d| {
            d.create_session(&NewSession {
                cwd,
                agent: AgentKind::Codex,
                title: None,
                class: SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
                provider: None,
            })
            .map(|s| s.id)
        })
        .unwrap();
    let service = Push::new(
        db.clone(),
        &navak_remote::MachineId(uuid::Uuid::new_v4().to_string()),
        Some(&prefix),
    );
    let devices =
        Devices::new(db, Arc::new(SocketConnections::default())).with_push(service.clone());
    let stop = CancellationToken::new();
    let binding = service.bind("https://desk.example.test", &stop);
    let key = service.key(true).unwrap().public_key();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let _client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let socket = ReadConnection::new(listener.accept().unwrap().0);
    binding.control(&devices,token.expose(),&serde_json::to_vec(&serde_json::json!({
        "op":"subscribe","application_key":key,"subscription":{"endpoint":"https://web.push.apple.com/test-only-notice","keys":{
            "p256dh":"BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4","auth":"BTBZMqHH6r4Tts7J_aSIgg"}}
    })).unwrap(),&socket).unwrap();

    let idle = devices.gate.idle_limit();
    let mut other = service.0.db.get(&device).unwrap().unwrap();
    other.id = DeviceId::generate(&OsEntropy).unwrap();
    other.token_hash = DeviceToken::generate(&OsEntropy).unwrap().hash();
    other.created_at = 0;
    other.last_seen_at = 0;
    service.0.db.insert(other.clone()).unwrap();
    credential::write(
        &service.target(&other.id),
        &Secret::new(b"fixture-invalid-record".to_vec()),
    )
    .unwrap();
    assert_eq!(binding.subscribers(idle).unwrap(), vec![device.clone()]);
    service.0.db.delete(&other.id).unwrap();
    other.last_seen_at = SystemClock.now();
    service.0.db.insert(other.clone()).unwrap();
    let roster = binding.subscribers(idle).unwrap();
    assert!(roster.contains(&device) && roster.contains(&other.id));
    assert!(binding.packet(&other.id, &session, idle, None).is_err());
    service.0.db.delete(&other.id).unwrap();
    let sink = Sink {
        posted: AtomicUsize::new(0),
        started: tokio::sync::Notify::new(),
        wait: false,
        outcome: Delivery::Accepted,
    };
    assert_eq!(
        binding
            .send_one(device.clone(), session.clone(), idle, None, &sink, || false)
            .await
            .unwrap(),
        None
    );
    let invisible = SessionId(uuid::Uuid::new_v4().to_string());
    assert!(
        binding
            .send_one(device.clone(), invisible, idle, None, &sink, || true)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(sink.posted.load(Ordering::Relaxed), 0);
    let hidden = session.clone();
    service
        .0
        .db
        .call_blocking(move |db| db.archive_session(&hidden))
        .unwrap();
    assert!(
        binding
            .send_one(device.clone(), session.clone(), idle, None, &sink, || true)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(sink.posted.load(Ordering::Relaxed), 0);
    let visible = session.clone();
    service
        .0
        .db
        .call_blocking(move |db| db.unarchive_session(&visible))
        .unwrap();
    let temporary = Sink {
        posted: AtomicUsize::new(0),
        started: tokio::sync::Notify::new(),
        wait: false,
        outcome: Delivery::Retry,
    };
    assert!(
        binding
            .send_one(
                device.clone(),
                session.clone(),
                idle,
                None,
                &temporary,
                || true
            )
            .await
            .is_err()
    );
    assert_eq!(temporary.posted.load(Ordering::Relaxed), 1);
    let version = binding
        .send_one(device.clone(), session.clone(), idle, None, &sink, || true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        binding
            .send_one(
                device.clone(),
                session.clone(),
                idle,
                Some(version),
                &sink,
                || true
            )
            .await
            .unwrap(),
        None
    );
    assert_eq!(sink.posted.load(Ordering::Relaxed), 1);

    // The earlier successful send left a permit; use a fresh signal for this delivery.
    let pending = Sink {
        wait: true,
        started: tokio::sync::Notify::new(),
        ..sink
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let (outcome, ()) = tokio::join!(
            binding.send_one(
                device.clone(),
                session.clone(),
                idle,
                None,
                &pending,
                || true
            ),
            async {
                pending.started.notified().await;
                devices
                    .revoke(navak_ipc::DeviceRef {
                        id: device.as_str().into(),
                    })
                    .await
                    .unwrap();
            }
        );
        assert_eq!(outcome.unwrap(), None);
    })
    .await
    .unwrap();
    assert!(binding.subscribers(idle).unwrap().is_empty());
    // A provider's late 410 for a previous subscription must preserve its replacement.
    let target = service.target(&device);
    let old = Secret::new(b"fixture-one".to_vec());
    let fresh = Secret::new(b"fixture-two".to_vec());
    credential::write(&target, &fresh).unwrap();
    let (_, timestamp) = credential::read_versioned(&target).unwrap().unwrap();
    let token = CancellationToken::new();
    binding
        .finish(
            &device,
            version_of(&old, timestamp),
            &token,
            &Delivery::Gone,
        )
        .unwrap();
    assert!(credential::read(&target).unwrap().is_some());
    binding
        .finish(
            &device,
            version_of(&fresh, timestamp),
            &token,
            &Delivery::Gone,
        )
        .unwrap();
    assert!(credential::read(&target).unwrap().is_none());
    assert_eq!(
        binding
            .send_one(device, session, idle, None, &pending, || true)
            .await
            .unwrap(),
        None
    );
}
