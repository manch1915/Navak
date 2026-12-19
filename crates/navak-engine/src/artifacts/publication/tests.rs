use super::*;
use crate::secrets::Masking;
use navak_artifacts::ArtifactKind;
use navak_core::model::{AgentKind, NewSession, SessionClass};
use navak_ipc::{DecideOutbox, OutboxDecision, SecretValue};
use navak_store::Db;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

struct Credentials(String);

impl Drop for Credentials {
    fn drop(&mut self) {
        if let Ok(keys) = navak_win::credential::list(&self.0) {
            for key in keys {
                let _ = navak_win::credential::delete(&key);
            }
        }
    }
}

const TOKEN: &str = "fixture-publication-bearer";
const SOURCE: &str = "Отчёт\nfixture-publication-bearer\nVersion one.\n";
struct Fixture {
    service: Publications,
    owner: SessionId,
    other: SessionId,
    id: String,
    _keys: Credentials,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let keys = Credentials(format!("Navak/test-artifact-publish/{}/", Uuid::new_v4()));
        let store = Store::open(dir.path().join("settings.sqlite")).unwrap();
        let masking = Masking::detached();
        let outbox = Outbox::new(store.clone(), Arc::new(|_| {}), masking.clone());
        let artifacts = Artifacts::new(dir.path().into(), masking);
        let service = Publications::new(artifacts, store.clone(), outbox, Some(&keys.0));
        let (owner, other) = store
            .call(|db| {
                let new = NewSession {
                    agent: AgentKind::Claude,
                    cwd: "C:\\fixture".into(),
                    title: None,
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                    provider: None,
                };
                Ok((db.create_session(&new)?.id, db.create_session(&new)?.id))
            })
            .await
            .unwrap();
        let session: SessionId = owner.clone();
        let id = service
            .artifacts
            .with_store(move |library, _| {
                library
                    .create(
                        "Отчёт",
                        ArtifactKind::Markdown,
                        SOURCE,
                        Some(session.as_str()),
                    )
                    .map(|m| m.id)
                    .map_err(store_error)
            })
            .await
            .unwrap();
        Self {
            service,
            owner,
            other,
            id,
            _keys: keys,
            _dir: dir,
        }
    }

    async fn hold(&self, key: &str) -> PublicationHeld {
        self.service
            .hold(self.owner.clone(), self.id.clone(), 1, key.into())
            .await
            .unwrap()
    }
    async fn entry(&self, card: &PublicationHeld) -> OutboxEntry {
        let id = card.id.clone();
        self.service
            .store
            .call(move |db| db.outbox_entry(&id))
            .await
            .unwrap()
    }
    async fn approve(
        &self,
        card: &PublicationHeld,
        desktop: bool,
    ) -> Result<navak_ipc::OutboxDecided, RpcError> {
        self.service
            .outbox
            .decide_from_peer(
                DecideOutbox {
                    id: card.id.clone(),
                    decision: OutboxDecision::Approve,
                    operation_id: format!("approve-{}", card.id),
                    expected_revision: Some(card.revision),
                },
                desktop,
            )
            .await
    }
    async fn claim(&self, card: &PublicationHeld) -> OutboxEntry {
        self.approve(card, true).await.unwrap();
        self.service
            .outbox
            .begin_sending(card.id.clone())
            .await
            .unwrap()
    }

    async fn failed_send(&self, entry: OutboxEntry, expected: OutboxFailure) {
        let result = self.service.send_entry(&entry).await.map(|_| ());
        assert_eq!(result, Err(expected));
        self.service
            .outbox
            .finish_sending(entry.id, result, None)
            .await
            .unwrap();
    }
}

pub(crate) async fn read_request(conn: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
    let mut frame = Vec::new();
    let (head, size) = loop {
        let mut buf = [0; 4096];
        let read = conn.read(&mut buf).await.unwrap();
        assert!(read > 0 && frame.len() < 64 * 1024);
        frame.extend_from_slice(&buf[..read]);
        if let Some(i) = frame.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&frame[..i]).unwrap();
            let size: usize = headers
                .lines()
                .find_map(|h| {
                    let (k, v) = h.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse().unwrap())
                })
                .unwrap_or_else(|| {
                    assert!(headers.starts_with("GET "));
                    0
                });
            break (i + 4, size);
        }
    };
    assert!(size < 64 * 1024);
    while frame.len() < head + size {
        let mut buf = [0; 4096];
        let read = conn.read(&mut buf).await.unwrap();
        assert!(read > 0);
        frame.extend_from_slice(&buf[..read]);
    }
    (
        String::from_utf8(frame[..head].to_vec()).unwrap(),
        frame[head..].to_vec(),
    )
}

#[tokio::test]
async fn approval_delivers_the_version_at_the_link_in_the_receipt() {
    use navak_core::outbox::{OutboxCheck, OutboxState};
    let fixture = Fixture::new().await;
    let svc = &fixture.service;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let filename = format!("{}-v1.md", fixture.id);
    let public_url = format!("{origin}/files/{filename}");
    svc.configure(
        format!("{origin}/dav"),
        Some(format!("{origin}/files")),
        Some(SecretValue::new(TOKEN)),
    )
    .await
    .unwrap();
    crate::outbox_exec::Sender::new(
        svc.outbox.clone(),
        crate::outbox_exec::SendSettings {
            timeout: Duration::from_secs(5),
            env: Vec::new(),
            work_dir: fixture._dir.path().join("outbox"),
        },
    )
    .with_publications(svc.clone())
    .start()
    .await;
    let card = fixture.hold("public-link").await;
    assert_eq!(fixture.entry(&card).await.state, OutboxState::Pending);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );

    let server = tokio::spawn(async move {
        let (mut upload, _) = listener.accept().await.unwrap();
        let (request, uploaded) = read_request(&mut upload).await;
        assert!(request.starts_with(&format!("PUT /dav/{filename} HTTP/1.1\r\n")));
        upload
            .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let (mut public, _) = listener.accept().await.unwrap();
        let (request, _) = read_request(&mut public).await;
        assert!(request.starts_with(&format!("GET /files/{filename} HTTP/1.1\r\n")));
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            uploaded.len()
        );
        public.write_all(head.as_bytes()).await.unwrap();
        public.write_all(&uploaded).await.unwrap();
    });
    fixture.approve(&card, true).await.unwrap();
    let receipt = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let entry = fixture.entry(&card).await;
            if !matches!(entry.state, OutboxState::Approved | OutboxState::Sending) {
                assert_eq!(entry.state, OutboxState::Sent);
                break entry.result.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(receipt.check, OutboxCheck::UploadAccepted);
    assert_eq!(receipt.output_tail, public_url);
    let reader = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let bytes = reader
        .get(&receipt.output_tail)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let expected = svc.artifacts.masking.mask(SOURCE);
    assert_ne!(expected, SOURCE);
    assert_eq!(bytes.as_ref(), expected.as_bytes());
    server.await.unwrap();
}

#[tokio::test]
async fn webdav_checks_owner_and_sealed_bytes_before_one_put() {
    let fixture = Fixture::new().await;
    let svc = &fixture.service;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let (frames, mut received) = tokio::sync::mpsc::unbounded_channel();
    let server = tokio::spawn(async move {
        loop {
            let (mut conn, _) = listener.accept().await.unwrap();
            let number = requests.fetch_add(1, Ordering::SeqCst) + 1;
            assert!(frames.send(read_request(&mut conn).await).is_ok());
            let response: &[u8] = match number {
                1 => b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                2 => b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                _ => continue, // Connection dropped after accepting the PUT.
            };
            conn.write_all(response).await.unwrap();
        }
    });

    assert!(
        svc.hold(
            fixture.owner.clone(),
            fixture.id.clone(),
            1,
            "missing".into()
        )
        .await
        .is_err()
    );
    let url = format!("{host}/dav");
    let public = format!("{host}/public");
    let status = svc
        .configure(
            url.clone(),
            Some(public.clone()),
            Some(SecretValue::new(TOKEN)),
        )
        .await
        .unwrap();
    assert!(status.has_token);
    assert_eq!(status.url.as_deref(), Some(format!("{url}/").as_str()));
    assert!(
        svc.hold(
            fixture.other.clone(),
            fixture.id.clone(),
            1,
            "foreign".into()
        )
        .await
        .is_err()
    );
    let card = fixture.hold("publish").await;
    assert_eq!(fixture.hold("publish").await, card);
    let pending = fixture.entry(&card).await;
    assert!(!pending.text.contains(TOKEN));
    assert!(pending.text.contains(&public));
    assert_eq!(
        svc.send_entry(&pending).await,
        Err(OutboxFailure::TargetChanged)
    );
    assert_eq!(
        fixture.approve(&card, false).await.unwrap_err().code,
        navak_ipc::ErrorCode::Other(navak_ipc::roles::FORBIDDEN_CODE.into())
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    fixture.approve(&card, true).await.unwrap();

    // Adding a later version never changes the approved bytes of version one.
    let id = fixture.id.clone();
    svc.artifacts
        .with_store(move |library, _| {
            library
                .update(&id, "later")
                .map(|_| ())
                .map_err(store_error)
        })
        .await
        .unwrap();
    let filename = format!("{}-v1.md", fixture.id);
    let sender = crate::outbox_exec::Sender::new(
        svc.outbox.clone(),
        crate::outbox_exec::SendSettings {
            timeout: Duration::from_secs(3),
            env: Vec::new(),
            work_dir: fixture._dir.path().join("outbox"),
        },
    )
    .with_publications(svc.clone());
    Box::pin(sender.send(card.id.clone())).await;
    Box::pin(sender.send(card.id.clone())).await;
    let sent = fixture.entry(&card).await;
    assert_eq!(
        sent.state,
        navak_core::outbox::OutboxState::Sent,
        "{:?}",
        sent.failure
    );
    let result = sent.result.as_ref().unwrap();
    assert_eq!(
        result.check,
        navak_core::outbox::OutboxCheck::UploadAccepted
    );
    let link = &result.output_tail;
    assert_eq!(link, &format!("{public}/{filename}"));
    let (headers, body) = received.recv().await.unwrap();
    assert!(headers.starts_with(&format!("PUT /dav/{filename} HTTP/1.1\r\n")));
    assert!(headers.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("authorization") && value.trim() == format!("Bearer {TOKEN}")
        })
    }));
    let expected = svc.artifacts.masking.mask(SOURCE);
    assert!(!expected.contains(TOKEN));
    assert!(body == expected.as_bytes());
    assert!(
        pending
            .text
            .contains(&format!("{:x}", Sha256::digest(&body)))
    );
    assert!(svc.send_entry(&sent).await.is_err());
    assert_eq!(count.load(Ordering::SeqCst), 1);

    let card = fixture.hold("rotate").await;
    let owned = fixture.claim(&card).await;
    svc.configure(
        url.clone(),
        Some(public.clone()),
        Some(SecretValue::new("rotated-fixture-credential")),
    )
    .await
    .unwrap();
    fixture
        .failed_send(owned, OutboxFailure::TargetChanged)
        .await;
    let card = fixture.hold("changed-bytes").await;
    let owned = fixture.claim(&card).await;
    svc.artifacts.masking.learn("Version one");
    fixture
        .failed_send(owned, OutboxFailure::TargetChanged)
        .await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let redirect = fixture.claim(&fixture.hold("redirect").await).await;
    fixture
        .failed_send(redirect, OutboxFailure::SendFailed)
        .await;
    assert_eq!(count.load(Ordering::SeqCst), 2);

    let pending_archive = fixture.hold("archive").await;
    let lost = fixture.claim(&fixture.hold("lost-response").await).await;
    let session = fixture.owner.clone();
    svc.store.call(move |db| {
        assert!(matches!(db.archive_session(&session), Err(navak_store::Error::SessionBusy(id)) if id == session));
        assert!(matches!(db.delete_session(&session), Err(navak_store::Error::SessionBusy(id)) if id == session));
        Ok(())
    }).await.unwrap();
    fixture
        .failed_send(lost, OutboxFailure::OutcomeUnknown)
        .await;
    assert_eq!(count.load(Ordering::SeqCst), 3);
    let session = fixture.owner.clone();
    assert!(
        svc.store
            .call(move |db| db.archive_session(&session))
            .await
            .unwrap()
    );
    fixture.approve(&pending_archive, true).await.unwrap();
    Box::pin(sender.send(pending_archive.id.clone())).await;
    assert_eq!(
        fixture.entry(&pending_archive).await.failure,
        Some(OutboxFailure::TargetChanged)
    );
    assert_eq!(count.load(Ordering::SeqCst), 3);
    let session = fixture.owner.clone();
    assert!(
        svc.store
            .call(move |db| db.delete_session(&session))
            .await
            .unwrap()
    );
    assert!(!svc.disable().await.unwrap().has_token);
    server.abort();
}

#[tokio::test]
async fn a_queued_publication_rechecks_the_owner_rule_after_the_first_put() {
    let fixture = Fixture::new().await;
    let svc = &fixture.service;
    let rules = crate::tool_rules::ToolRules::in_memory();
    svc.outbox.set_tool_rules(rules.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}/dav/", listener.local_addr().unwrap());
    svc.configure(url, None, Some(SecretValue::new(TOKEN)))
        .await
        .unwrap();
    let first = fixture.claim(&fixture.hold("first").await).await;
    let second = fixture.claim(&fixture.hold("second").await).await;
    let (arrived, on_first_put) = tokio::sync::oneshot::channel();
    let (release, may_reply) = tokio::sync::oneshot::channel();
    let count = Arc::new(AtomicUsize::new(0));
    let accepted = count.clone();
    let server = tokio::spawn(async move {
        let mut gate = Some((arrived, may_reply));
        loop {
            let (mut conn, _) = listener.accept().await.unwrap();
            let (head, _) = read_request(&mut conn).await;
            assert!(head.starts_with("PUT /dav/"));
            accepted.fetch_add(1, Ordering::SeqCst);
            if let Some((arrived, may_reply)) = gate.take() {
                arrived.send(()).unwrap();
                may_reply.await.unwrap();
            }
            conn.write_all(
                b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        }
    });
    let queued = async {
        on_first_put.await.unwrap();
        // The sender's initial rule check has passed. Poll the actual publication future
        // once while the first PUT holds its mutex; no scheduler timing is assumed.
        assert!(svc.outbox.denied_by_rule(&second).await.is_none());
        let mut send = Box::pin(svc.send_entry(&second));
        tokio::select! {
            biased;
            _ = &mut send => panic!("publication did not wait for the first PUT"),
            () = std::future::ready(()) => {}
        }
        rules.save("version = 1\n[[rule]]\nid = 'no-publication'\naction = 'deny'\ntool = 'artifact.publish'\n")
            .await.unwrap();
        release.send(()).unwrap();
        send.await
    };
    let (first_result, second_result) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(Box::pin(svc.send_entry(&first)), queued)
    })
    .await
    .unwrap();
    assert!(first_result.is_ok());
    assert_eq!(second_result, Err(OutboxFailure::DeniedByRule));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    svc.outbox
        .finish_sending(first.id, first_result.map(|_| ()), None)
        .await
        .unwrap();
    svc.outbox
        .finish_sending(second.id, second_result.map(|_| ()), None)
        .await
        .unwrap();
    server.abort();
}

#[tokio::test]
async fn addresses_and_credential_slot_survive_reopen() {
    let fixture = Fixture::new().await;
    let svc = &fixture.service;
    for url in [
        "http://example.test/",
        "https://@example.test/",
        "https://user:pw@example.test/",
        "https://example.test/a?token=x",
        "https://example.test/#public",
        "file:///C:/path",
        "https://example.test/path%2Fname",
        "https://example.test/%2e%2e/path",
        "https://example.test/fixture%2dpublication-bearer",
    ] {
        assert!(
            svc.configure(url.into(), None, Some(SecretValue::new(TOKEN)))
                .await
                .is_err()
        );
    }
    let url = "https://example.test/dav/";
    svc.configure(url.into(), None, Some(SecretValue::new(TOKEN)))
        .await
        .unwrap();
    assert!(
        svc.configure("https://other.test/dav/".into(), None, None)
            .await
            .is_err()
    );
    let json = svc
        .store
        .call(|db: &mut Db| db.setting("artifacts.webdav_publication"))
        .await
        .unwrap()
        .unwrap();
    assert!(!json.contains(TOKEN));
    // Interrupt a rotation after writing its fresh key, before switching the active slot.
    let mut journal: serde_json::Value = serde_json::from_str(&json).unwrap();
    let nonce = Uuid::new_v4().to_string();
    let hash = format!("{:x}", Sha256::digest(url.as_bytes()));
    let orphan = format!("{}artifact-publish/{hash}/{nonce}", fixture._keys.0);
    journal["retired"] = serde_json::json!([{ "address_hash": hash, "nonce": nonce }]);
    svc.store
        .call(move |db| db.set_setting("artifacts.webdav_publication", &journal.to_string()))
        .await
        .unwrap();
    navak_win::credential::write(
        &orphan,
        &navak_win::Secret::from("discarded-fixture-token".to_owned()),
    )
    .unwrap();
    let reopened = Store::open(fixture._dir.path().join("settings.sqlite")).unwrap();
    let fresh = Masking::detached();
    let svc = Publications::new(
        Artifacts::new(fixture._dir.path().into(), fresh.clone()),
        reopened.clone(),
        Outbox::new(reopened, Arc::new(|_| {}), fresh.clone()),
        Some(&fixture._keys.0),
    );
    assert!(svc.settings().await.unwrap().has_token);
    assert!(navak_win::credential::read(&orphan).unwrap().is_none());
    assert!(!fresh.mask(TOKEN).contains(TOKEN));
    assert!(
        svc.configure(url.into(), None, None)
            .await
            .unwrap()
            .has_token
    );
    svc.disable().await.unwrap();
    assert_eq!(svc.settings().await.unwrap().url, None);
}
