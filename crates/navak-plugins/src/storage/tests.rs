use super::*;
use crate::package::tests::{WASM, build, manifest_for, trusted};
use crate::{MANIFEST_FILE, WASM_FILE};
use navak_update::testing::TestKey;
use std::sync::RwLock;

pub(crate) struct Library {
    pub(crate) store: Store,
    trust: Arc<RwLock<TrustedPublishers>>,
    key: TestKey,
}

impl Library {
    pub(crate) fn new(store: Store) -> Self {
        let key = TestKey::generate().unwrap();
        let trust = Arc::new(RwLock::new(trusted("tester", &key)));
        Self { store, trust, key }
    }

    pub(crate) fn install(&self, manifest: &[u8], wasm: &[u8], grant: bool) -> String {
        let bytes = build(&self.key, &[(MANIFEST_FILE, manifest), (WASM_FILE, wasm)]);
        let package = verify_package(
            &bytes,
            &self.trust.read().unwrap(),
            &PackageLimits::default(),
        )
        .unwrap();
        let id = package.manifest().id.clone();
        let digest = crate::package::wasm_sha256(&bytes);
        self.store
            .call_blocking(move |db| {
                let old = db.plugin_record(&id)?;
                let previous = old
                    .as_ref()
                    .map(|row| serde_json::from_str(&row.record).unwrap());
                let mut next = PluginRecord::after_install(previous.as_ref(), &package).unwrap();
                if grant {
                    next.confirm(&package.manifest().permissions).unwrap();
                }
                Ok(db
                    .install_plugin(
                        &id,
                        old.as_ref().map(|row| row.revision.as_str()),
                        &digest,
                        &serde_json::to_string(&next).unwrap(),
                        &bytes,
                    )?
                    .unwrap())
            })
            .unwrap()
    }

    pub(crate) fn open(&self, id: &str, revision: &str) -> Result<InstalledStorage, StorageError> {
        let trust = self.trust.clone();
        InstalledStorage::open(self.store.clone(), id, revision, move || {
            trust.read().unwrap().clone()
        })
    }
}

fn fixture(id: &str) -> String {
    manifest_for("tester").replace("id = \"hello\"", &format!("id = \"{id}\""))
        + "\n[permissions]\nstorage = true\n"
}

#[test]
fn storage_rejects_a_damaged_archive_even_with_matching_digest_and_approved_record() {
    let library = Library::new(Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap());
    let rev = library.install(fixture("alpha").as_bytes(), WASM, true);
    let replaced = library
        .store
        .call_blocking(move |db| {
            let row = db.plugin_record("alpha")?.unwrap();
            let mut archive = db.plugin_archive("alpha", &rev)?.unwrap();
            *archive.last_mut().unwrap() ^= 1;
            Ok(db
                .install_plugin(
                    "alpha",
                    Some(&rev),
                    &crate::package::wasm_sha256(&archive),
                    &row.record,
                    &archive,
                )?
                .unwrap())
        })
        .unwrap();
    assert_eq!(
        library.open("alpha", &replaced).unwrap_err(),
        StorageError::Denied
    );
}

#[test]
fn enabling_a_plugin_without_requested_storage_does_not_grant_it() {
    let library = Library::new(Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap());
    let rev = library.install(manifest_for("tester").as_bytes(), WASM, true);
    assert_eq!(
        library.open("hello", &rev).unwrap_err(),
        StorageError::Denied
    );
}

#[test]
fn both_storage_operations_require_trust_at_the_transaction_boundary() {
    use std::sync::atomic::AtomicUsize;

    let library = Library::new(Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap());
    let revision = library.install(fixture("alpha").as_bytes(), WASM, true);
    let reader = library.open("alpha", &revision).unwrap();
    reader.set("key".into(), "original".into()).unwrap();

    // Vary the last valid sample: call entry or admission into the transaction.
    let open = |valid_samples| {
        let samples = AtomicUsize::new(0);
        let trusted = library.trust.read().unwrap().clone();
        InstalledStorage::open(library.store.clone(), "alpha", &revision, move || {
            if samples.fetch_add(1, Ordering::SeqCst) < valid_samples {
                trusted.clone()
            } else {
                TrustedPublishers::default()
            }
        })
        .unwrap()
    };
    for valid_samples in [2, 3] {
        assert_eq!(
            open(valid_samples).get("key".into()),
            Err(StorageError::Denied)
        );
        assert_eq!(
            open(valid_samples).set("key".into(), "replacement".into()),
            Err(StorageError::Denied)
        );
    }
    assert_eq!(
        reader.get("key".into()).unwrap().as_deref(),
        Some("original")
    );
}

#[test]
fn closing_the_channel_during_the_last_publisher_read_denies_get_and_rolls_back_set() {
    use std::sync::{Mutex, atomic::AtomicUsize, mpsc};
    use std::time::Duration;
    let library = Library::new(Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap());
    let revision = library.install(fixture("alpha").as_bytes(), WASM, true);
    let observer = library.open("alpha", &revision).unwrap();
    observer.set("example".into(), "original".into()).unwrap();
    for write in [false, true] {
        let live = Arc::new(AtomicBool::new(true));
        let observed = Arc::clone(&live);
        let trusted = library.trust.read().unwrap().clone();
        let calls = AtomicUsize::new(0);
        let (entered, at_last_read) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let pending = InstalledStorage::open_while_active(
            library.store.clone(),
            "alpha",
            &revision,
            move || {
                // The signed open, call entry and transaction entry have already checked the key.
                if calls.fetch_add(1, Ordering::SeqCst) == 3 {
                    entered.send(()).unwrap();
                    wait.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
                }
                trusted.clone()
            },
            move || observed.load(Ordering::Acquire),
        )
        .unwrap();
        let worker = std::thread::spawn(move || {
            if write {
                pending.set("example".into(), "replacement".into())
            } else {
                pending.get("example".into()).map(|_| ())
            }
        });
        at_last_read.recv_timeout(Duration::from_secs(10)).unwrap();
        live.store(false, Ordering::Release);
        resume.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), Err(StorageError::Denied));
        assert_eq!(
            observer.get("example".into()).unwrap().as_deref(),
            Some("original")
        );
    }
}

#[test]
fn queued_storage_calls_observe_a_publisher_change() {
    use std::sync::mpsc;
    use std::time::Duration;

    let library = Library::new(Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap());
    let rev = library.install(fixture("alpha").as_bytes(), WASM, true);
    let original = library.open("alpha", &rev).unwrap();
    original.set("key".into(), "original".into()).unwrap();
    for write in [false, true] {
        let trust = Arc::clone(&library.trust);
        let (entry, sampled) = mpsc::channel();
        let grant = InstalledStorage::open(library.store.clone(), "alpha", &rev, move || {
            let snapshot = trust.read().unwrap().clone();
            let _ = entry.send(());
            snapshot
        })
        .unwrap();
        sampled.recv().unwrap(); // The signed package has been verified.
        let (started, occupied) = mpsc::channel();
        std::thread::scope(|threads| {
            let store = library.store.clone();
            let trust = Arc::clone(&library.trust);
            threads.spawn(move || {
                store
                    .call_blocking(move |_| {
                        started.send(()).unwrap();
                        sampled.recv_timeout(Duration::from_secs(10)).unwrap();
                        *trust.write().unwrap() = TrustedPublishers::default();
                        Ok(())
                    })
                    .unwrap()
            });
            occupied.recv().unwrap();
            if write {
                assert_eq!(
                    grant.set("key".into(), "replacement".into()),
                    Err(StorageError::Denied)
                );
            } else {
                assert_eq!(grant.get("key".into()), Err(StorageError::Denied));
            }
        });
        *library.trust.write().unwrap() = trusted("tester", &library.key);
        assert_eq!(grant.get("key".into()), Err(StorageError::Denied));
        assert_eq!(
            original.get("key".into()).unwrap().as_deref(),
            Some("original")
        );
    }
}

#[test]
fn storage_requires_the_installed_owner_grant_and_live_trust() {
    let mut library =
        Library::new(Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap());
    let manifest = fixture("alpha");
    let rev = library.install(manifest.as_bytes(), WASM, false);
    assert_eq!(
        library.open("alpha", &rev).unwrap_err(),
        StorageError::Denied
    );
    let rev = library.install(manifest.as_bytes(), WASM, true);
    let old = library.open("alpha", &rev).unwrap();
    old.set("shared".into(), "original".into()).unwrap();
    let other_rev = library.install(fixture("beta").as_bytes(), WASM, true);
    let other = library.open("beta", &other_rev).unwrap();
    assert_eq!(other.get("shared".into()).unwrap(), None);
    other.set("shared".into(), "second".into()).unwrap();
    assert_eq!(
        old.get("shared".into()).unwrap().as_deref(),
        Some("original")
    );

    *library.trust.write().unwrap() = TrustedPublishers::default();
    assert_eq!(old.get("shared".into()), Err(StorageError::Denied));
    assert_eq!(
        old.set("shared".into(), "changed".into()),
        Err(StorageError::Denied)
    );
    *library.trust.write().unwrap() = trusted("tester", &library.key);
    assert_eq!(old.get("shared".into()), Err(StorageError::Denied));
    let old = library.open("alpha", &rev).unwrap();
    let disabled_rev = library
        .store
        .call_blocking(move |db| {
            let row = db.plugin_record("alpha")?.unwrap();
            let mut record: PluginRecord = serde_json::from_str(&row.record).unwrap();
            record.enabled = false;
            Ok(db
                .set_plugin_record("alpha", &rev, &serde_json::to_string(&record).unwrap())?
                .unwrap())
        })
        .unwrap();
    assert_eq!(
        library.open("alpha", &disabled_rev).unwrap_err(),
        StorageError::Denied
    );
    assert_eq!(old.get("shared".into()), Err(StorageError::Denied));
    assert_eq!(
        old.set("shared".into(), String::new()),
        Err(StorageError::Denied)
    );

    library.key = TestKey::generate().unwrap();
    *library.trust.write().unwrap() = trusted("tester", &library.key);
    let replacement = library.install(manifest.as_bytes(), WASM, true);
    assert_eq!(
        library
            .open("alpha", &replacement)
            .unwrap()
            .get("shared".into())
            .unwrap(),
        None
    );
}

#[test]
fn full_key_count_allows_an_overwrite() {
    let library = Library::new(Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap());
    let revision = library.install(fixture("alpha").as_bytes(), WASM, true);
    let grant = library.open("alpha", &revision).unwrap();
    for i in 0..1024 {
        grant.set(i.to_string(), String::new()).unwrap();
    }
    assert_eq!(
        grant.set("extra".into(), String::new()),
        Err(StorageError::Limit)
    );
    grant.set("0".into(), "updated".into()).unwrap();
    assert_eq!(grant.get("0".into()).unwrap().as_deref(), Some("updated"));
}

#[test]
fn two_connections_cannot_spend_the_same_remaining_quota() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("storage.db");
    let library = Library::new(Store::open(&path).unwrap());
    let revision = library.install(fixture("alpha").as_bytes(), WASM, true);
    let first = library.open("alpha", &revision).unwrap();
    let trust = library.trust;
    let second =
        InstalledStorage::open(Store::open(path).unwrap(), "alpha", &revision, move || {
            trust.read().unwrap().clone()
        })
        .unwrap();
    for i in 0..15 {
        let key = format!("k{i}");
        let value = "x".repeat(65536 - key.len());
        first.set(key, value).unwrap();
    }
    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        let write = |storage: InstalledStorage, key: &str| {
            ready.wait();
            storage.set(key.into(), "y".repeat(65535))
        };
        let a = threads.spawn(move || write(first, "a"));
        let b = threads.spawn(move || write(second, "b"));
        let results = [a.join().unwrap(), b.join().unwrap()];
        assert!(results.contains(&Ok(())));
        assert!(results.contains(&Err(StorageError::Limit)));
    });
}

#[test]
fn restart_preserves_quota_and_atomic_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("storage.db");
    let library = Library::new(Store::open(&path).unwrap());
    let rev = library.install(fixture("alpha").as_bytes(), WASM, true);
    let grant = library.open("alpha", &rev).unwrap();
    // 16 values, each with its key, fill exactly 1 MiB.
    for i in 0..16 {
        let key = format!("k{i}");
        let value = "\0".repeat(65536 - key.len());
        grant.set(key, value).unwrap();
    }
    drop(grant);
    let trust = library.trust.clone();
    drop(library);
    let grant = InstalledStorage::open(Store::open(path).unwrap(), "alpha", &rev, move || {
        trust.read().unwrap().clone()
    })
    .unwrap();
    assert_eq!(grant.get("k0".into()).unwrap().unwrap().len(), 65534);
    assert_eq!(
        grant.set("k0".into(), "x".repeat(65535)),
        Err(StorageError::Limit)
    );
    assert_eq!(grant.get("k0".into()).unwrap().unwrap().len(), 65534);
    grant.set("k0".into(), "short".into()).unwrap();
    grant.set("new".into(), "ok".into()).unwrap();
    assert_eq!(
        grant.set("k0".into(), "x".repeat(65537)),
        Err(StorageError::Limit)
    );
    assert_eq!(grant.get("é".repeat(129)), Err(StorageError::Limit));
    assert_eq!(
        grant.set(String::new(), String::new()),
        Err(StorageError::Limit)
    );
    assert_eq!(grant.get("k0".into()).unwrap().as_deref(), Some("short"));
}
