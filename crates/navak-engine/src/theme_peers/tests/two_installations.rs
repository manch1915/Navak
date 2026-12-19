//! Two durable homes, ordinary peer workers, genuine HTTP handlers and TLS on loopback.
//! The approvals use the internal owner test fixture; installed desktop registration is
//! verified separately. Each client trusts only the synthetic loopback CA.

use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use navak_core::appearance::ThemeRecord;
use navak_remote::{
    Clock as _, Device, DeviceId, DeviceKey, DeviceStore as _, DeviceToken, OsEntropy, Scope,
    SystemClock,
};
use std::{net::Ipv4Addr, time::Duration};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::TlsAcceptor;

use crate::test_certificates as certificates;

struct Listener {
    http: JoinHandle<()>,
    tls: JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.http.abort();
        self.tls.abort();
    }
}

fn acceptor() -> TlsAcceptor {
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(
            STANDARD.decode(certificates::CERT).unwrap(),
        )],
        PrivatePkcs8KeyDer::from(STANDARD.decode(certificates::KEY).unwrap()).into(),
    )
    .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

async fn socket() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
}

async fn serve(home: &Home, front: TcpListener) -> Listener {
    let back = socket().await;
    let local = back.local_addr().unwrap();
    let http = home.spawn_http(back);
    let acceptor = acceptor();
    let tls = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = front.accept() => {
                    let (stream, _) = accepted.unwrap();
                    let acceptor = acceptor.clone();
                    connections.spawn(async move {
                        let mut protected = acceptor.accept(stream).await.unwrap();
                        // The destination is the fixed listener of this fixture.
                        let mut private = TcpStream::connect(local).await.unwrap();
                        let _ = tokio::io::copy_bidirectional(&mut protected, &mut private).await;
                    });
                }
                Some(done) = connections.join_next(), if !connections.is_empty() => { done.unwrap(); }
            }
        }
    });
    Listener { http, tls }
}

fn choose(home: &Home, choice: UiTheme, at: u64) {
    theme::edit(
        &home.binding.service.0.file,
        theme::LookEdit {
            theme: Some(choice),
            ..Default::default()
        },
        at,
    )
    .unwrap();
}

fn current(home: &Home) -> ThemeRecord {
    let service = &home.binding.service.0;
    theme::exchange(&service.file, &service.machine, None, now())
        .unwrap()
        .unwrap()
}

async fn received(home: &Home, expected: ThemeRecord) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if current(home) == expected
                && home
                    .decide(Request::Status)
                    .peers
                    .iter()
                    .any(|p| p.phase == Phase::Connected)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("the normal worker to merge the peer theme and report Connected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paired_services_pull_the_theme_over_tls_and_revoke_it_across_restart() {
    exercise_peer_scope(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independently_approved_colour_settings_converge_over_tls_across_restart() {
    exercise_peer_scope(true).await;
}

async fn exercise_peer_scope(colors: bool) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let root = reqwest::Certificate::from_der(&STANDARD.decode(certificates::CA).unwrap()).unwrap();
    let client = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .tls_certs_only([root])
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap();
    let front_a = socket().await;
    let front_b = socket().await;
    let prefix = format!("NavakTest/peer-transport-{}", uuid::Uuid::new_v4());
    let mut a = Home::with_scope(
        &format!("https://{}", front_a.local_addr().unwrap()),
        &prefix,
        colors,
    );
    let mut b = Home::with_scope(
        &format!("https://{}", front_b.local_addr().unwrap()),
        &prefix,
        colors,
    );
    let _server_b = serve(&b, front_b).await;
    let t = now();
    for (home, private) in [(&a, "fixture-a"), (&b, "fixture-b")] {
        let path = &home.binding.service.0.file;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            serde_json::to_vec(&serde_json::json!({"private_fixture":private})).unwrap(),
        )
        .unwrap();
    }
    theme::edit(
        &a.binding.service.0.file,
        theme::LookEdit {
            accent: Some("rose"),
            ..Default::default()
        },
        t - 2,
    )
    .unwrap();
    theme::edit(
        &b.binding.service.0.file,
        theme::LookEdit {
            tint: Some("warm"),
            ..Default::default()
        },
        t - 1,
    )
    .unwrap();
    choose(&a, UiTheme::Dark, t - 2);
    choose(&b, UiTheme::Light, t - 1);
    let a_before = current(&a);
    let b_before = current(&b);
    let peer = a.approve(&b.card);
    let unilateral = a.binding.prepare(&peer).unwrap().unwrap();
    assert!(matches!(
        fetch(&client, &unilateral).await,
        Err(Phase::Waiting)
    ));
    assert_eq!(current(&a), a_before);

    // The link and sequence survive restart. Only the second approval permits a read.
    a.restart();
    assert_eq!(b.approve(&a.card), peer);
    let _server_a = serve(&a, front_a).await;
    let phone = DeviceToken::generate(&OsEntropy).unwrap();
    b.binding
        .service
        .0
        .db
        .insert(Device {
            id: DeviceId::generate(&OsEntropy).unwrap(),
            name: "test phone".into(),
            key: DeviceKey::from_bytes(&[1; 32]).unwrap(),
            token_hash: phone.hash(),
            scopes: [Scope::Read, Scope::Send, Scope::Approve]
                .into_iter()
                .collect(),
            created_at: SystemClock.now(),
            last_seen_at: SystemClock.now(),
            revoked_at: None,
        })
        .unwrap();
    let (cookie, proof) = phone.expose().split_at(32);
    let blocked = client
        .post(format!("{}/v1/peer/theme/read", b.card.origin))
        .header("cookie", format!("navak_device={cookie}"))
        .header("x-navak-device-proof", proof)
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), reqwest::StatusCode::FORBIDDEN);

    let poll_a = a.spawn_poller(client.clone());
    received(&a, b_before).await;
    choose(&a, UiTheme::System, now());
    let latest = current(&a);
    let poll_b = b.spawn_poller(client.clone());
    received(&b, latest).await;
    let doc = |home: &Home| {
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(&home.binding.service.0.file).unwrap(),
        )
        .unwrap()
    };
    assert_eq!(doc(&a)["tint"].as_str(), colors.then_some("warm"));
    assert_eq!(doc(&b)["accent"].as_str(), colors.then_some("rose"));
    for (home, private) in [(&a, "fixture-a"), (&b, "fixture-b")] {
        let raw = std::fs::read(&home.binding.service.0.file).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["private_fixture"],
            private
        );
    }

    a.restart();
    poll_a.await.unwrap();
    // A restored client may present an already accepted number. Keep the grant and
    // its counter, show the explicit repair state and stop periodic attempts.
    let repeated = a.binding.prepare(&peer).unwrap().unwrap();
    assert!(fetch(&client, &repeated).await.is_ok());
    let stale = fetch(&client, &repeated).await.unwrap_err();
    assert_eq!(stale, Phase::NeedsPairing);
    a.binding.record_attempt(&peer, stale);
    assert_eq!(
        a.decide(Request::Status).peers[0].phase,
        Phase::NeedsPairing
    );
    assert!(a.binding.prepare(&peer).unwrap().is_none());
    b.revoke(&peer);
    a.restart();
    let revoked = a.binding.prepare(&peer).unwrap().unwrap();
    assert!(revoked.request.seq > unilateral.request.seq);
    assert!(matches!(
        fetch(&client, &revoked).await,
        Err(Phase::Waiting)
    ));
    b.binding.close();
    poll_b.await.unwrap();
    assert_eq!(current(&b), latest);
}
