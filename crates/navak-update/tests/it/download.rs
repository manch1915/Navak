//! Downloads against a small HTTP server on 127.0.0.1 inside the test.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Spec, verified};
use navak_update::{DownloadError, DownloadLimits, Downloader, Progress, http_client_builder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const NAME: &str = "Navak-0.2.0-win-x64.zip";

/// What the server sends for one request.
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    /// Body bytes actually written before the connection is closed.
    body: Vec<u8>,
}

type Behaviour = dyn Fn(usize, Option<u64>) -> Reply + Send + Sync;

struct Server {
    url: String,
    requests: Arc<AtomicUsize>,
    ranges: Arc<Mutex<Vec<Option<u64>>>>,
}

impl Server {
    async fn start(
        behaviour: impl Fn(usize, Option<u64>) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/{NAME}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let behaviour: Arc<Behaviour> = Arc::new(behaviour);
        let (count, seen) = (requests.clone(), ranges.clone());
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (behaviour, count, seen) = (behaviour.clone(), count.clone(), seen.clone());
                tokio::spawn(async move { serve(stream, &*behaviour, &count, &seen).await });
            }
        });
        Self {
            url,
            requests,
            ranges,
        }
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    fn ranges(&self) -> Vec<Option<u64>> {
        self.ranges.lock().unwrap().clone()
    }
}

async fn serve(
    mut stream: TcpStream,
    behaviour: &Behaviour,
    count: &AtomicUsize,
    seen: &Mutex<Vec<Option<u64>>>,
) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).await.unwrap_or(0) == 0 {
            return;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let range = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if !name.eq_ignore_ascii_case("range") {
            return None;
        }
        value
            .trim()
            .strip_prefix("bytes=")?
            .trim_end_matches('-')
            .parse::<u64>()
            .ok()
    });
    let index = count.fetch_add(1, Ordering::SeqCst);
    seen.lock().unwrap().push(range);
    let reply = behaviour(index, range);
    let mut out = format!("HTTP/1.1 {} X\r\nConnection: close\r\n", reply.status);
    for (name, value) in &reply.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    let _ = stream.write_all(out.as_bytes()).await;
    let _ = stream.write_all(&reply.body).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

/// The file as a well-behaved server sends it, honouring `Range`.
fn file_reply(data: &[u8], range: Option<u64>) -> Reply {
    match range {
        Some(start) if (start as usize) < data.len() => {
            let body = data[start as usize..].to_vec();
            Reply {
                status: 206,
                headers: vec![
                    ("Content-Length".into(), body.len().to_string()),
                    (
                        "Content-Range".into(),
                        format!("bytes {start}-{}/{}", data.len() - 1, data.len()),
                    ),
                ],
                body,
            }
        }
        _ => full_reply(data),
    }
}

/// A `200` with the whole body, ignoring any `Range`.
fn full_reply(data: &[u8]) -> Reply {
    Reply {
        status: 200,
        headers: vec![("Content-Length".into(), data.len().to_string())],
        body: data.to_vec(),
    }
}

/// A `200` that announces the whole body but breaks off after `cut` bytes.
fn broken_reply(data: &[u8], cut: usize) -> Reply {
    Reply {
        status: 200,
        headers: vec![("Content-Length".into(), data.len().to_string())],
        body: data[..cut].to_vec(),
    }
}

fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

fn limits(attempts: u32) -> DownloadLimits {
    DownloadLimits {
        hard_max_bytes: 1024 * 1024,
        require_https: false,
        attempts,
        retry_delay: Duration::from_millis(10),
    }
}

fn downloader(dir: &Path, limits: DownloadLimits) -> Downloader {
    Downloader::with_client_builder(
        http_client_builder(&limits).no_proxy(),
        dir.to_path_buf(),
        limits,
    )
    .unwrap()
}

fn progress() -> watch::Sender<Progress> {
    watch::channel(Progress::default()).0
}

fn partial(dir: &Path) -> std::path::PathBuf {
    dir.join(format!("{NAME}.part"))
}

#[tokio::test]
async fn downloads_and_verifies_in_the_background() {
    let data = payload(100_000);
    let served = data.clone();
    let server = Server::start(move |_, range| file_reply(&served, range)).await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let (handle, progress) = downloader(dir.path(), limits(1)).spawn(manifest);
    let ready = handle.await.unwrap().expect("download");

    assert_eq!(ready.path, dir.path().join(NAME));
    assert_eq!(std::fs::read(&ready.path).unwrap(), data);
    assert_eq!(ready.size, data.len() as u64);
    assert_eq!(ready.version.to_string(), "0.2.0");
    assert!(!partial(dir.path()).exists());
    assert_eq!(
        *progress.borrow(),
        Progress {
            downloaded: 100_000,
            total: 100_000
        }
    );
    assert_eq!(server.ranges(), vec![None]);
}

#[tokio::test]
async fn break_midway_is_resumed_with_range_on_the_next_call() {
    let data = payload(50_000);
    let served = data.clone();
    let server = Server::start(move |i, range| {
        if i == 0 {
            broken_reply(&served, 20_000)
        } else {
            file_reply(&served, range)
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));
    let downloader = downloader(dir.path(), limits(1));

    let err = downloader
        .prepare(&manifest, &progress())
        .await
        .expect_err("first try breaks");
    assert!(err.is_retryable(), "{err:?}");
    assert_eq!(
        std::fs::metadata(partial(dir.path())).unwrap().len(),
        20_000
    );
    assert!(!dir.path().join(NAME).exists());

    let ready = downloader
        .prepare(&manifest, &progress())
        .await
        .expect("resumed");
    assert_eq!(std::fs::read(ready.path).unwrap(), data);
    assert_eq!(server.ranges(), vec![None, Some(20_000)]);
    assert!(!partial(dir.path()).exists());
}

#[tokio::test]
async fn retries_after_a_break_and_a_busy_server() {
    let data = payload(30_000);
    let served = data.clone();
    let server = Server::start(move |i, range| match i {
        0 => Reply {
            status: 503,
            headers: vec![("Content-Length".into(), "0".into())],
            body: vec![],
        },
        1 => broken_reply(&served, 10_000),
        _ => file_reply(&served, range),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let ready = downloader(dir.path(), limits(3))
        .prepare(&manifest, &progress())
        .await
        .expect("retried");
    assert_eq!(std::fs::read(ready.path).unwrap(), data);
    assert_eq!(server.ranges(), vec![None, None, Some(10_000)]);
}

#[tokio::test]
async fn gives_up_after_the_allowed_attempts() {
    let server = Server::start(|_, _| Reply {
        status: 503,
        headers: vec![("Content-Length".into(), "0".into())],
        body: vec![],
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, b"whatever"));
    let err = downloader(dir.path(), limits(2))
        .prepare(&manifest, &progress())
        .await
        .expect_err("503");
    assert!(matches!(err, DownloadError::Status(503)), "{err:?}");
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn substituted_content_is_deleted_and_named() {
    let data = payload(40_000);
    let mut forged = data.clone();
    forged[12_345] ^= 0xff;
    let server = Server::start(move |_, range| file_reply(&forged, range)).await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let err = downloader(dir.path(), limits(3))
        .prepare(&manifest, &progress())
        .await
        .expect_err("forged");
    match &err {
        DownloadError::HashMismatch { expected, actual } => {
            assert_eq!(*expected, common::sha256_hex(&data));
            assert_ne!(expected, actual);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(err.to_string().contains("hash mismatch"), "{err}");
    assert!(!partial(dir.path()).exists());
    assert!(!dir.path().join(NAME).exists());
    // A hash mismatch is not retried.
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn body_larger_than_announced_by_content_length_is_refused() {
    let data = payload(10_000);
    let mut bigger = data.clone();
    bigger.extend_from_slice(&[0u8; 5_000]);
    let server = Server::start(move |_, _| full_reply(&bigger)).await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let err = downloader(dir.path(), limits(2))
        .prepare(&manifest, &progress())
        .await
        .expect_err("too big");
    assert!(
        matches!(err, DownloadError::SizeExceeded { expected: 10_000 }),
        "{err:?}"
    );
    assert!(!partial(dir.path()).exists());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn body_larger_than_the_manifest_without_length_is_cut_off() {
    let data = payload(10_000);
    let mut bigger = data.clone();
    bigger.extend_from_slice(&[7u8; 50_000]);
    // No Content-Length: the body runs until the connection closes.
    let server = Server::start(move |_, _| Reply {
        status: 200,
        headers: vec![],
        body: bigger.clone(),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let err = downloader(dir.path(), limits(1))
        .prepare(&manifest, &progress())
        .await
        .expect_err("too big");
    assert!(matches!(err, DownloadError::SizeExceeded { .. }), "{err:?}");
    assert!(!partial(dir.path()).exists());
    assert!(!dir.path().join(NAME).exists());
}

#[tokio::test]
async fn server_without_range_support_restarts_from_zero() {
    let data = payload(60_000);
    let served = data.clone();
    let server = Server::start(move |i, _| {
        if i == 0 {
            broken_reply(&served, 25_000)
        } else {
            full_reply(&served)
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let ready = downloader(dir.path(), limits(2))
        .prepare(&manifest, &progress())
        .await
        .expect("restart");
    assert_eq!(std::fs::read(ready.path).unwrap(), data);
    // The client asked to resume, the server sent everything, the file is still exact.
    assert_eq!(server.ranges(), vec![None, Some(25_000)]);
}

#[tokio::test]
async fn wrong_range_drops_the_partial_file_and_starts_over() {
    let data = payload(20_000);
    let served = data.clone();
    let server = Server::start(move |i, range| match i {
        0 => broken_reply(&served, 5_000),
        // Claims to continue at 4 000 instead of 5 000.
        1 => Reply {
            status: 206,
            headers: vec![
                ("Content-Length".into(), (served.len() - 4_000).to_string()),
                (
                    "Content-Range".into(),
                    format!("bytes 4000-{}/{}", served.len() - 1, served.len()),
                ),
            ],
            body: served[4_000..].to_vec(),
        },
        _ => file_reply(&served, range),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let ready = downloader(dir.path(), limits(3))
        .prepare(&manifest, &progress())
        .await
        .expect("recovered");
    assert_eq!(std::fs::read(ready.path).unwrap(), data);
    assert_eq!(server.ranges(), vec![None, Some(5_000), None]);
}

#[tokio::test]
async fn verified_file_already_in_place_needs_no_request() {
    let data = payload(1_000);
    let server = Server::start(|_, _| Reply {
        status: 500,
        headers: vec![],
        body: vec![],
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(NAME), &data).unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let ready = downloader(dir.path(), limits(1))
        .prepare(&manifest, &progress())
        .await
        .expect("ready");
    assert_eq!(ready.path, dir.path().join(NAME));
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn stale_file_in_place_is_replaced() {
    let data = payload(1_000);
    let served = data.clone();
    let server = Server::start(move |_, range| file_reply(&served, range)).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(NAME), b"old package").unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let ready = downloader(dir.path(), limits(1))
        .prepare(&manifest, &progress())
        .await
        .expect("ready");
    assert_eq!(std::fs::read(ready.path).unwrap(), data);
}

#[tokio::test]
async fn package_over_the_hard_limit_is_refused_before_any_request() {
    let server = Server::start(|_, _| Reply {
        status: 500,
        headers: vec![],
        body: vec![],
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut spec = Spec::new(&server.url, b"x");
    spec.size = 2 * 1024 * 1024;
    let manifest = verified(&spec);

    let err = downloader(dir.path(), limits(1))
        .prepare(&manifest, &progress())
        .await
        .expect_err("over limit");
    assert!(matches!(err, DownloadError::TooLarge { .. }), "{err:?}");
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn plain_http_is_refused_when_https_is_required() {
    let server = Server::start(|_, _| Reply {
        status: 500,
        headers: vec![],
        body: vec![],
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&server.url, b"x"));
    let downloader = Downloader::new(dir.path().to_path_buf(), DownloadLimits::default()).unwrap();

    let err = downloader
        .prepare(&manifest, &progress())
        .await
        .expect_err("http refused");
    assert!(matches!(err, DownloadError::Url(_)), "{err:?}");
    assert_eq!(server.requests(), 0);
}

/// Every event recorded on this thread, as `message field=value ...` lines.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<String>>>);

impl Captured {
    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// Records this thread's events until the guard is dropped.
///
/// A second dispatcher is kept alive beside the recording one. With a single
/// dispatcher registered, a callsite first reached by another test's thread is
/// judged by that thread's default (none) and cached as never enabled, and the
/// event this test waits for is then dropped.
fn capture() -> (
    Captured,
    (tracing::Dispatch, tracing::subscriber::DefaultGuard),
) {
    let captured = Captured::default();
    let beside = tracing::Dispatch::new(Captured::default());
    let guard = tracing::subscriber::set_default(captured.clone());
    (captured, (beside, guard))
}

struct Line<'a>(&'a mut String);

impl tracing::field::Visit for Line<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

impl tracing::Subscriber for Captured {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = String::new();
        event.record(&mut Line(&mut line));
        self.0.lock().unwrap().push(line);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn the_ready_event_does_not_name_the_local_folder() {
    let data = payload(1_000);
    let served = data.clone();
    let server = Server::start(move |_, range| file_reply(&served, range)).await;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("PROFILEMARK").join("updates");
    let manifest = verified(&Spec::new(&server.url, &data));
    let (captured, _guard) = capture();

    downloader(&dir, limits(1))
        .prepare(&manifest, &progress())
        .await
        .expect("ready");

    let lines = captured.lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("update package ready")),
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains("PROFILEMARK")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn the_retry_warning_does_not_name_the_package_url() {
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let url = format!("http://{address}/{NAME}?signature=QUERYMARK");
    let dir = tempfile::tempdir().unwrap();
    let manifest = verified(&Spec::new(&url, b"package"));
    let (captured, _guard) = capture();

    let err = downloader(dir.path(), limits(2))
        .prepare(&manifest, &progress())
        .await
        .expect_err("nothing listens");

    let lines = captured.lines();
    assert!(matches!(err, DownloadError::Network(_)), "{err:?}");
    assert!(
        lines.iter().any(|line| line.contains("retrying")),
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains("QUERYMARK")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn a_staging_file_linked_elsewhere_is_not_written_through() {
    let data = payload(2_000);
    let served = data.clone();
    let server = Server::start(move |_, _| full_reply(&served)).await;
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim.txt");
    // Looks like a partial download; the server ignores the range and the
    // download starts over from byte zero.
    std::fs::write(&victim, vec![b'v'; 1_000]).unwrap();
    std::fs::hard_link(&victim, partial(dir.path())).unwrap();
    let manifest = verified(&Spec::new(&server.url, &data));

    let ready = downloader(dir.path(), limits(1))
        .prepare(&manifest, &progress())
        .await
        .expect("ready");

    assert_eq!(std::fs::read(ready.path).unwrap(), data);
    assert_eq!(std::fs::read(&victim).unwrap(), vec![b'v'; 1_000]);
}

#[tokio::test]
async fn reads_the_manifest_and_its_signature_and_stops_at_the_limit() {
    let server = Server::start(|index, _| {
        full_reply(if index == 0 {
            b"{\"format\":1}"
        } else {
            b"untrusted comment: x\n"
        })
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let (manifest, signature) = downloader(dir.path(), limits(1))
        .fetch_manifest(&server.url)
        .await
        .unwrap();
    assert_eq!(manifest, b"{\"format\":1}");
    assert_eq!(signature, "untrusted comment: x\n");
    assert_eq!(server.requests(), 2);

    let big = vec![b' '; navak_update::MAX_MANIFEST_BYTES + 1];
    let server = Server::start(move |_, _| full_reply(&big)).await;
    let error = downloader(dir.path(), limits(1))
        .fetch_manifest(&server.url)
        .await
        .unwrap_err();
    assert!(matches!(error, DownloadError::ManifestTooLarge), "{error}");

    let strict = DownloadLimits {
        require_https: true,
        ..limits(1)
    };
    let error = downloader(dir.path(), strict)
        .fetch_manifest("http://127.0.0.1:9/latest.json")
        .await
        .unwrap_err();
    assert!(matches!(error, DownloadError::Url(_)), "{error}");
}
