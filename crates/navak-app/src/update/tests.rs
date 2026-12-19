//! The update model, its service against a local HTTP server, the hand-over to
//! `Update.exe` and what the next window finds.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use navak_core::config::UpdateConfig;
use navak_update::testing::TestKey;
use navak_update::{DownloadLimits, Version};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use super::after::{self, After, Marker};
use super::apply::{self, updater_args};
use super::service::{self, Event, Job, Service, ServiceConfig};
use super::settings::{Settings, address_allowed};
use super::*;

// --- A small HTTP server --------------------------------------------------------------

/// Files by path; the first `cut` answers for one path stop after half the body.
#[derive(Clone, Default)]
struct Files {
    by_path: HashMap<String, Vec<u8>>,
    cut: Option<(String, usize)>,
}

struct Server {
    base: String,
    hits: Arc<AtomicUsize>,
}

impl Server {
    /// Listens on 127.0.0.1 and serves what `files` makes for that address.
    async fn start(files: impl FnOnce(&str) -> Files) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let files = Arc::new(Mutex::new(files(&base)));
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let files = files.clone();
                let counter = counter.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).await.unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    counter.fetch_add(1, Ordering::SeqCst);
                    let reply = answer(&String::from_utf8_lossy(&head), &files);
                    let _ = stream.write_all(&reply).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { base, hits }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn answer(head: &str, files: &Mutex<Files>) -> Vec<u8> {
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let range: Option<usize> = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if !name.eq_ignore_ascii_case("range") {
            return None;
        }
        value
            .trim()
            .strip_prefix("bytes=")?
            .trim_end_matches('-')
            .parse()
            .ok()
    });
    let (body, cut) = {
        let mut files = files.lock().unwrap();
        let body = files.by_path.get(&path).cloned();
        let cut = match &mut files.cut {
            Some((cut_path, left)) if *cut_path == path && *left > 0 => {
                *left -= 1;
                true
            }
            _ => false,
        };
        (body, cut)
    };
    let Some(body) = body else {
        return b"HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
    };
    let (status, extra, body) = match range {
        Some(start) if start > 0 && start < body.len() => (
            206,
            format!(
                "Content-Range: bytes {start}-{}/{}\r\n",
                body.len() - 1,
                body.len()
            ),
            body[start..].to_vec(),
        ),
        _ => (200, String::new(), body),
    };
    let sent = if cut {
        &body[..body.len() / 2]
    } else {
        &body[..]
    };
    let mut out = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(sent);
    out
}

fn package_bytes() -> Vec<u8> {
    (0..50_000u32).map(|i| (i * 7 % 251) as u8).collect()
}

fn sha256_hex(data: &[u8]) -> String {
    navak_update::sha256_of(data).unwrap()
}

fn manifest_json(base: &str, version: &str, package: &[u8]) -> Vec<u8> {
    serde_json::json!({
        "format": 1,
        "version": version,
        "channel": "stable",
        "pub_date": "2026-01-01T00:00:00Z",
        "expires": "2099-01-01T00:00:00Z",
        "package": {
            "url": format!("{base}/Navak-{version}-full.nupkg"),
            "name": format!("Navak-{version}-full.nupkg"),
            "size": package.len(),
            "sha256": sha256_hex(package),
        },
    })
    .to_string()
    .into_bytes()
}

/// A release of `version` served from `base`, the manifest signed with `key`.
fn release(key: &TestKey, base: &str, version: &str, package: &[u8]) -> Files {
    let json = manifest_json(base, version, package);
    let mut by_path = HashMap::new();
    by_path.insert(
        "/latest.json.minisig".to_owned(),
        key.sign(&json).into_bytes(),
    );
    by_path.insert("/latest.json".to_owned(), json);
    by_path.insert(format!("/Navak-{version}-full.nupkg"), package.to_vec());
    Files { by_path, cut: None }
}

fn config(server: &Server, key: &TestKey, dir: &Path, attempts: u32) -> ServiceConfig {
    ServiceConfig {
        manifest_url: server.url("/latest.json"),
        keys: key.trusted_keys().unwrap(),
        current: Version::new(0, 1, 0),
        updates_dir: dir.to_path_buf(),
        limits: DownloadLimits {
            require_https: false,
            attempts,
            retry_delay: Duration::from_millis(10),
            ..DownloadLimits::default()
        },
        pipe_name: r"\\.\pipe\navak-update-test-nobody".to_owned(),
    }
}

fn enabled() -> Settings {
    Settings::from_config(&UpdateConfig {
        manifest_url: "https://updates.example.invalid/latest.json".to_owned(),
        check_hours: 24,
    })
}

/// A check driven through the model as the window drives it.
async fn checked(config: &ServiceConfig) -> UpdateModel {
    let mut model = UpdateModel::new(&enabled(), true, true, Instant::now());
    model.begin_check(Instant::now(), true).unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let outcome = service::check(config, &tx).await;
    drop(tx);
    while let Some(event) = rx.recv().await {
        if let Event::Progress { version, progress } = event {
            model.progress(version, progress);
        }
    }
    model.checked(outcome);
    model
}

// --- Through the service --------------------------------------------------------------

#[tokio::test]
async fn no_newer_version_is_up_to_date_and_nothing_is_downloaded() {
    let key = TestKey::generate().unwrap();
    let server = Server::start(|base| release(&key, base, "0.1.0", &package_bytes())).await;
    let dir = tempfile::tempdir().unwrap();

    let model = checked(&config(&server, &key, dir.path(), 1)).await;

    assert_eq!(model.phase(), &Phase::UpToDate);
    assert_eq!(server.hits(), 2, "the manifest and its signature only");
    assert!(
        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
        "nothing downloaded"
    );
}

#[tokio::test]
async fn a_newer_version_is_downloaded_and_ready() {
    let key = TestKey::generate().unwrap();
    let package = package_bytes();
    let server = Server::start(|base| release(&key, base, "0.2.0", &package)).await;
    let dir = tempfile::tempdir().unwrap();

    let model = checked(&config(&server, &key, dir.path(), 1)).await;

    let Phase::Ready(prepared) = model.phase() else {
        panic!("{:?}", model.phase());
    };
    assert_eq!(prepared.version, Version::new(0, 2, 0));
    assert_eq!(std::fs::read(&prepared.path).unwrap(), package);
    assert_eq!(model.ready_to_apply(), Ok(prepared));
    // The next automatic check waits: there is a package to apply.
    assert_eq!(model.next_due(), None);
}

#[tokio::test]
async fn a_manifest_signed_by_another_key_or_altered_is_refused_before_any_download() {
    let key = TestKey::generate().unwrap();
    let stranger = TestKey::generate().unwrap();
    let package = package_bytes();
    let dir = tempfile::tempdir().unwrap();

    let server = Server::start(|base| release(&stranger, base, "0.2.0", &package)).await;
    let model = checked(&config(&server, &key, dir.path(), 1)).await;
    assert_eq!(model.phase(), &Phase::Failed(Failure::Signature));
    assert_eq!(server.hits(), 2);

    let server = Server::start(|base| {
        let mut files = release(&key, base, "0.2.0", &package);
        // Signed by the right key, then a byte changed: the price goes up.
        let json = String::from_utf8(files.by_path["/latest.json"].clone()).unwrap();
        let altered = json.replace("\"0.2.0\"", "\"0.2.1\"");
        files
            .by_path
            .insert("/latest.json".to_owned(), altered.into_bytes());
        files
    })
    .await;
    let model = checked(&config(&server, &key, dir.path(), 1)).await;
    assert_eq!(model.phase(), &Phase::Failed(Failure::Signature));
    assert_eq!(server.hits(), 2);
    assert!(
        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
        "nothing downloaded"
    );
}

#[tokio::test]
async fn an_unsupported_signature_container_gets_its_own_update_error() {
    let key = TestKey::generate().unwrap();
    let package = package_bytes();
    let dir = tempfile::tempdir().unwrap();
    for extra in [
        b"synthetic unsupported record\n".to_vec(),
        vec![b'x'; navak_update::MAX_SIGNATURE_BYTES],
    ] {
        let server = Server::start(|base| {
            let mut files = release(&key, base, "0.2.0", &package);
            files
                .by_path
                .get_mut("/latest.json.minisig")
                .unwrap()
                .extend(extra);
            files
        })
        .await;
        let model = checked(&config(&server, &key, dir.path(), 1)).await;
        assert_eq!(model.phase(), &Phase::Failed(Failure::SignatureFormat));
        assert_eq!(server.hits(), 2);
    }
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[tokio::test]
async fn a_broken_download_is_resumed_and_then_ready() {
    let key = TestKey::generate().unwrap();
    let package = package_bytes();
    let server = Server::start(|base| Files {
        cut: Some(("/Navak-0.2.0-full.nupkg".to_owned(), 1)),
        ..release(&key, base, "0.2.0", &package)
    })
    .await;
    let dir = tempfile::tempdir().unwrap();

    let model = checked(&config(&server, &key, dir.path(), 3)).await;

    let Phase::Ready(prepared) = model.phase() else {
        panic!("{:?}", model.phase());
    };
    assert_eq!(std::fs::read(&prepared.path).unwrap(), package);
    assert_eq!(
        server.hits(),
        4,
        "manifest, signature, broken answer, resumed one"
    );
}

#[tokio::test]
async fn a_download_that_keeps_breaking_fails_with_a_network_reason_and_waits() {
    let key = TestKey::generate().unwrap();
    let package = package_bytes();
    let server = Server::start(|base| Files {
        cut: Some(("/Navak-0.2.0-full.nupkg".to_owned(), 100)),
        ..release(&key, base, "0.2.0", &package)
    })
    .await;
    let dir = tempfile::tempdir().unwrap();

    let model = checked(&config(&server, &key, dir.path(), 2)).await;

    assert_eq!(model.phase(), &Phase::Failed(Failure::Network));
    assert!(!model.is_due(Instant::now()), "no retry right away");
    // What arrived stays for the next check to resume from.
    assert!(dir.path().join("Navak-0.2.0-full.nupkg.part").is_file());
}

#[tokio::test]
async fn the_service_thread_answers_jobs_in_order() {
    let key = TestKey::generate().unwrap();
    let package = package_bytes();
    let server = Server::start(|base| release(&key, base, "0.2.0", &package)).await;
    let dir = tempfile::tempdir().unwrap();
    let (service, mut events) = Service::spawn(config(&server, &key, dir.path(), 1)).unwrap();

    service.send(Job::Check).unwrap();
    let outcome = loop {
        match events.recv().await {
            Some(Event::Checked(outcome)) => break outcome,
            Some(Event::Progress { .. }) => {}
            other => panic!("{other:?}"),
        }
    };
    assert!(matches!(outcome, Ok(Checked::Ready(_))), "{outcome:?}");

    // No engine on that pipe: the census does not know.
    service.send(Job::Census).unwrap();
    let census = events.recv().await;
    assert!(matches!(census, Some(Event::Census(None))), "{census:?}");
}

// --- The model alone ------------------------------------------------------------------

#[test]
fn updates_are_off_without_an_address_or_keys_and_nothing_starts() {
    let empty = Settings::from_config(&UpdateConfig::default());
    let now = Instant::now();
    let mut model = UpdateModel::new(&empty, true, true, now);
    assert_eq!(model.phase(), &Phase::Off(Off::NoAddress));
    assert_eq!(model.next_due(), None);
    assert_eq!(
        model.begin_check(now + Duration::from_secs(3600), true),
        Err(CheckRefusal::Off(Off::NoAddress))
    );

    let mut model = UpdateModel::new(&enabled(), false, true, now);
    assert_eq!(model.phase(), &Phase::Off(Off::NoKeys));
    assert_eq!(
        model.begin_check(now, true),
        Err(CheckRefusal::Off(Off::NoKeys))
    );

    let model = UpdateModel::new(&Settings::unreadable(), true, true, now);
    assert_eq!(model.phase(), &Phase::Off(Off::BadSettings));
}

#[test]
fn without_keys_the_reason_is_the_keys_even_with_no_address_or_bad_settings() {
    // Setting an address cannot help a build that trusts no key: the user is told
    // how to update instead of being sent to config.toml.
    let now = Instant::now();
    for settings in [
        Settings::from_config(&UpdateConfig::default()),
        Settings::unreadable(),
    ] {
        let mut model = UpdateModel::new(&settings, false, true, now);
        assert_eq!(model.phase(), &Phase::Off(Off::NoKeys));
        assert_eq!(
            model.begin_check(now, true),
            Err(CheckRefusal::Off(Off::NoKeys))
        );
    }
}

#[test]
fn this_build_has_updates_off_until_an_address_is_set() {
    // The release keys are compiled in, but no address is: the window never starts the
    // service thread on its own.
    let no_address = Settings::from_config(&UpdateConfig {
        manifest_url: String::new(),
        check_hours: 24,
    });
    let model = UpdateModel::new(
        &no_address,
        keys::trusted_keys().is_some(),
        true,
        Instant::now(),
    );
    assert_eq!(model.phase(), &Phase::Off(Off::NoAddress));
}

#[test]
fn checks_wait_after_start_repeat_by_the_interval_and_back_off_after_a_failure() {
    let t0 = Instant::now();
    let mut model = UpdateModel::new(&enabled(), true, true, t0);
    assert!(!model.is_due(t0));
    assert_eq!(
        model.begin_check(t0, false),
        Err(CheckRefusal::TooSoon(FIRST_CHECK_DELAY))
    );
    let t1 = t0 + FIRST_CHECK_DELAY;
    model.begin_check(t1, false).unwrap();
    assert_eq!(model.begin_check(t1, true), Err(CheckRefusal::Busy));
    model.checked(Ok(Checked::UpToDate));
    assert_eq!(model.next_due(), Some(t1 + Duration::from_secs(24 * 3600)));

    // Asked for too soon, then allowed.
    assert!(matches!(
        model.begin_check(t1 + Duration::from_secs(1), true),
        Err(CheckRefusal::TooSoon(_))
    ));
    let t2 = t1 + MIN_MANUAL_GAP;
    model.begin_check(t2, true).unwrap();
    model.checked(Err(Failure::Network));
    assert_eq!(model.next_due(), Some(t2 + FAILURE_RETRY));
}

#[test]
fn applying_needs_a_ready_package_and_an_installed_copy() {
    let now = Instant::now();
    let prepared = PreparedUpdate {
        path: PathBuf::from(r"C:\u\updates\Navak-0.2.0-full.nupkg"),
        version: Version::new(0, 2, 0),
        size: 3,
        sha256: "0".repeat(64),
    };
    let mut model = UpdateModel::new(&enabled(), true, false, now);
    assert_eq!(model.ready_to_apply(), Err(ApplyRefusal::NotReady));
    model.begin_check(now, true).unwrap();
    model.checked(Ok(Checked::Ready(prepared.clone())));
    assert_eq!(
        model.ready_to_apply(),
        Err(ApplyRefusal::NotInstalled(Version::new(0, 2, 0)))
    );

    let mut model = UpdateModel::new(&enabled(), true, true, now);
    model.begin_check(now, true).unwrap();
    model.checked(Ok(Checked::Ready(prepared.clone())));
    model.applying();
    assert_eq!(model.ready_to_apply(), Err(ApplyRefusal::Busy));
    model.apply_failed(&Failure::UpdaterNotStarted, prepared.clone());
    assert_eq!(model.ready_to_apply(), Ok(&prepared));
    model.applying();
    model.apply_failed(&Failure::Damaged, prepared);
    assert_eq!(model.phase(), &Phase::Failed(Failure::Damaged));
}

#[test]
fn only_https_or_loopback_http_in_the_test_build_is_an_address() {
    assert!(address_allowed(
        "https://example.invalid/latest.json",
        false
    ));
    assert!(!address_allowed("http://127.0.0.1:8080/latest.json", false));
    assert!(address_allowed("http://127.0.0.1:8080/latest.json", true));
    assert!(address_allowed("http://localhost/latest.json", true));
    assert!(address_allowed("http://[::1]:9/latest.json", true));
    assert!(!address_allowed("http://example.invalid/latest.json", true));
    assert!(!address_allowed("http://127.0.0.1@example.invalid/x", true));
    assert!(!address_allowed("http://127.0.0.1.example.invalid/x", true));
    assert!(!address_allowed("file:///C:/latest.json", true));
}

// --- Hand-over to Update.exe ----------------------------------------------------------

fn prepared_in(dir: &Path, body: &[u8]) -> PreparedUpdate {
    let path = dir.join("Navak-0.2.0-full.nupkg");
    std::fs::write(&path, body).unwrap();
    PreparedUpdate {
        path,
        version: Version::new(0, 2, 0),
        size: body.len() as u64,
        sha256: sha256_hex(body),
    }
}

#[test]
fn the_package_is_checked_again_and_held_against_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let prepared = prepared_in(dir.path(), b"package");

    let held = apply::open_verified(&prepared, dir.path()).unwrap();
    // Held without write or delete sharing: it cannot be swapped now.
    assert!(std::fs::write(&prepared.path, b"evil!!!").is_err());
    assert!(std::fs::remove_file(&prepared.path).is_err());
    drop(held);

    std::fs::write(&prepared.path, b"evil!!!").unwrap();
    assert_eq!(
        apply::open_verified(&prepared, dir.path()).err(),
        Some(Failure::Damaged)
    );
    std::fs::write(&prepared.path, b"short").unwrap();
    assert_eq!(
        apply::open_verified(&prepared, dir.path()).err(),
        Some(Failure::Damaged)
    );
    std::fs::remove_file(&prepared.path).unwrap();
    assert_eq!(
        apply::open_verified(&prepared, dir.path()).err(),
        Some(Failure::Damaged)
    );
}

#[test]
fn a_package_outside_the_updates_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let prepared = prepared_in(other.path(), b"package");
    assert_eq!(
        apply::open_verified(&prepared, dir.path()).err(),
        Some(Failure::Damaged)
    );
}

#[test]
fn a_damaged_package_never_starts_the_updater_and_leaves_no_marker() {
    let root = tempfile::tempdir().unwrap();
    let layout = crate::install_layout::Layout {
        bin_dir: root.path().join("current"),
        root: root.path().to_path_buf(),
    };
    // No Update.exe at all: reaching the start would fail differently.
    let updates = root.path().join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    let mut prepared = prepared_in(&updates, b"package");
    prepared.sha256 = sha256_hex(b"other");
    let job = apply::ApplyJob {
        prepared,
        layout,
        updates_dir: updates.clone(),
        from: Version::new(0, 1, 0),
        pid: 1,
        restart_args: Vec::new(),
    };
    assert_eq!(apply::launch(&job).err(), Some(Failure::Damaged));
    assert!(!updates.join(after::MARKER_NAME).exists());
}

#[test]
fn a_missing_updater_is_reported_and_the_marker_removed() {
    let root = tempfile::tempdir().unwrap();
    let layout = crate::install_layout::Layout {
        bin_dir: root.path().join("current"),
        root: root.path().to_path_buf(),
    };
    let updates = root.path().join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    let job = apply::ApplyJob {
        prepared: prepared_in(&updates, b"package"),
        layout,
        updates_dir: updates.clone(),
        from: Version::new(0, 1, 0),
        pid: 1,
        restart_args: Vec::new(),
    };
    assert_eq!(apply::launch(&job).err(), Some(Failure::UpdaterNotStarted));
    assert!(!updates.join(after::MARKER_NAME).exists());
}

#[test]
fn the_updater_waits_for_the_window_and_restarts_it_with_the_given_arguments() {
    let args = updater_args(
        Path::new(r"C:\u\updates\Navak-0.2.0-full.nupkg"),
        42,
        Path::new(r"C:\u\updates\update-apply.log"),
        &["--update-act=after,quit".to_owned()],
    );
    let args: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [
            "apply",
            "--silent",
            "--waitPid",
            "42",
            "--package",
            r"C:\u\updates\Navak-0.2.0-full.nupkg",
            "--log",
            r"C:\u\updates\update-apply.log",
            "--",
            "--update-act=after,quit",
        ]
    );
    assert!(
        !updater_args(Path::new("p"), 1, Path::new("l"), &[])
            .iter()
            .any(|a| a == "--")
    );
}

// --- After the restart ----------------------------------------------------------------

#[test]
fn the_marker_is_read_once() {
    let dir = tempfile::tempdir().unwrap();
    after::write_marker(dir.path(), &Version::new(0, 1, 0), &Version::new(0, 1, 1)).unwrap();
    let marker = after::take_marker(dir.path()).unwrap();
    assert_eq!(
        (marker.from, marker.to),
        (Version::new(0, 1, 0), Version::new(0, 1, 1))
    );
    assert!(after::take_marker(dir.path()).is_none());

    std::fs::write(dir.path().join(after::MARKER_NAME), "not json").unwrap();
    assert!(after::take_marker(dir.path()).is_none());
    assert!(!dir.path().join(after::MARKER_NAME).exists());
}

fn marker(from: &str, to: &str, at: u64) -> Option<Marker> {
    Some(Marker {
        from: Version::parse(from).unwrap(),
        to: Version::parse(to).unwrap(),
        at,
    })
}

#[test]
fn the_new_version_waits_for_its_engine_and_offers_a_rollback_when_it_does_not_come() {
    let now = Instant::now();
    let current = Version::new(0, 1, 1);
    let mut after = After::classify(marker("0.1.0", "0.1.1", 1000), &current, 1010, now);
    assert!(matches!(after, After::Watching { .. }));
    assert!(
        !after.engine_answered("0.1.0"),
        "an old engine is not the new one"
    );
    assert!(!after.tick(now + Duration::from_secs(1), || None));
    let package = PathBuf::from(r"C:\u\Navak.Desktop\packages\Navak.Desktop-0.1.0-full.nupkg");
    assert!(after.tick(now + after::ENGINE_BACK_WAIT, || Some(package.clone())));
    assert_eq!(
        after,
        After::EngineNotBack {
            to: current.clone(),
            rollback: Some(package)
        }
    );
    // It comes late after all.
    assert!(after.engine_answered("0.1.1"));
    assert_eq!(after, After::Updated(current.clone()));

    let mut after = After::classify(marker("0.1.0", "0.1.1", 1000), &current, 1010, now);
    assert!(after.engine_answered("0.1.1"));
    assert_eq!(after, After::Updated(current));
}

#[test]
fn the_old_version_after_an_update_means_it_did_not_install() {
    let now = Instant::now();
    let after = After::classify(
        marker("0.1.0", "0.1.1", 1000),
        &Version::new(0, 1, 0),
        1010,
        now,
    );
    assert_eq!(after, After::NotApplied(Version::new(0, 1, 1)));
    let stale = After::classify(
        marker("0.1.0", "0.1.1", 1000),
        &Version::new(0, 1, 1),
        1000 + after::MARKER_MAX_AGE.as_secs() + 1,
        now,
    );
    assert_eq!(stale, After::Nothing);
    assert_eq!(
        After::classify(None, &Version::new(0, 1, 1), 0, now),
        After::Nothing
    );
}

#[test]
fn the_rollback_is_the_newest_older_full_package() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "Navak.Desktop-0.1.0-full.nupkg",
        "Navak.Desktop-0.0.9-full.nupkg",
        "Navak.Desktop-0.1.1-full.nupkg",
        "Navak.Desktop-0.1.1-delta.nupkg",
        "notes.txt",
    ] {
        std::fs::write(dir.path().join(name), b"x").unwrap();
    }
    std::fs::create_dir(dir.path().join("Navak.Desktop-0.1.0-rc.1-full.nupkg")).unwrap();
    assert_eq!(
        after::find_rollback(dir.path(), &Version::new(0, 1, 1)),
        Some(dir.path().join("Navak.Desktop-0.1.0-full.nupkg"))
    );
    assert_eq!(
        after::find_rollback(dir.path(), &Version::new(0, 0, 9)),
        None
    );
    assert_eq!(
        after::full_package_version("My-App-1.2.3-beta.1-full.nupkg"),
        Some(Version::parse("1.2.3-beta.1").unwrap())
    );
    assert_eq!(after::full_package_version("Navak-full.nupkg"), None);
}
