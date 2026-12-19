use std::{fs, sync::Barrier, thread};

use super::*;

const FIRST: &str = "art-0000000000000001";
const SECOND: &str = "art-0000000000000002";

#[test]
fn linked_sqlite_files_are_refused_before_opening_the_database() {
    for name in [
        "index.sqlite3",
        "index.sqlite3-journal",
        "index.sqlite3-wal",
        "index.sqlite3-shm",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("artifacts");
        let library = root.join(LIBRARY);
        fs::create_dir_all(&library).unwrap();
        let owner = temp.path().join("owner.sqlite3");
        let db = Connection::open(&owner).unwrap();
        db.execute_batch("CREATE TABLE notes(body TEXT); INSERT INTO notes VALUES('owner data')")
            .unwrap();
        drop(db);
        let original = fs::read(&owner).unwrap();
        fs::hard_link(&owner, library.join(name)).unwrap();
        assert!(
            matches!(ArtifactStore::open(root, Limits::default()), Err(ArtifactError::Io(e)) if e.kind() == std::io::ErrorKind::InvalidData),
            "{name}"
        );
        assert_eq!(fs::read(owner).unwrap(), original, "{name}");
    }
}

#[test]
fn unmarked_unrelated_sqlite_is_preserved_during_open() {
    for version in [0, 1, 2] {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().join(LIBRARY);
        fs::create_dir(&library).unwrap();
        let path = library.join("index.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE owner_notes(body TEXT); INSERT INTO owner_notes VALUES('private')",
        )
        .unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
        drop(db);
        let before = fs::read(&path).unwrap();
        assert!(matches!(
            ArtifactStore::open(temp.path(), Limits::default()),
            Err(ArtifactError::BadIndex(_))
        ));
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[test]
fn existing_unmarked_artifact_index_is_recognized_before_upgrade() {
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::open(temp.path(), Limits::default()).unwrap();
    let saved = store
        .create("note", ArtifactKind::Markdown, "kept", None)
        .unwrap();
    drop(store);
    let path = temp.path().join(LIBRARY).join("index.sqlite3");
    let old = Connection::open(path).unwrap();
    old.execute_batch(
        "DROP INDEX artifacts_trash_session; PRAGMA application_id=0; PRAGMA user_version=1",
    )
    .unwrap();
    drop(old);
    let store = ArtifactStore::open(temp.path(), Limits::default()).unwrap();
    assert_eq!(store.read(&saved.id, None).unwrap().1, "kept");
    assert_eq!(
        store
            .connection()
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn blob_reads_check_recorded_length_and_the_effective_limit() {
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::open(
        temp.path(),
        Limits {
            max_version_bytes: usize::MAX,
            ..Limits::default()
        },
    )
    .unwrap();
    assert_eq!(store.limits().max_version_bytes, MAX_VERSION_BYTES);
    let a = store
        .create("one", ArtifactKind::Html, "abc", None)
        .unwrap();
    let path = store.blobs.path.join(&a.versions[0].sha256);
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_len(MAX_VERSION_BYTES as u64 + 1).unwrap();
    drop(file);
    assert!(matches!(
        store.read(&a.id, None),
        Err(ArtifactError::Corrupt(_))
    ));
    assert!(matches!(
        store.update(&a.id, "abc"),
        Err(ArtifactError::Corrupt(_))
    ));
    store
        .connection()
        .execute(
            "UPDATE artifact_versions SET size=?1",
            [MAX_VERSION_BYTES + 1],
        )
        .unwrap();
    assert!(matches!(
        store.read(&a.id, None),
        Err(ArtifactError::TooLarge {
            limit: MAX_VERSION_BYTES,
            ..
        })
    ));
}

#[test]
fn oversized_legacy_blob_rolls_back_and_reopens_under_a_larger_limit() {
    let temp = tempfile::tempdir().unwrap();
    write_legacy(temp.path(), &legacy_meta(FIRST, None));
    let limits = Limits {
        max_version_bytes: 5,
        ..Limits::default()
    };
    assert!(matches!(
        ArtifactStore::open(temp.path(), limits.clone()),
        Err(ArtifactError::TooLarge { size: 6, limit: 5 })
    ));
    let store = ArtifactStore::open(temp.path(), Limits::default()).unwrap();
    assert_eq!(store.read(FIRST, None).unwrap().1, "shared");
    drop(store);
    let limited = ArtifactStore::open(temp.path(), limits).unwrap();
    assert!(matches!(
        limited.read(FIRST, None),
        Err(ArtifactError::TooLarge { size: 6, limit: 5 })
    ));
}

fn legacy_meta(id: &str, deleted_at: Option<u64>) -> ArtifactMeta {
    ArtifactMeta {
        id: id.into(),
        title: "Legacy".into(),
        kind: ArtifactKind::Markdown,
        session_id: Some("origin".into()),
        created_at: 42,
        versions: (1..=2)
            .map(|n| VersionInfo {
                n,
                sha256: format!("{:x}", Sha256::digest(b"shared")),
                size: 6,
                created_at: 42,
            })
            .collect(),
        deleted_at,
    }
}

fn write_legacy(root: &Path, meta: &ArtifactMeta) -> PathBuf {
    let directory = root.join(if meta.deleted_at.is_some() {
        "trash"
    } else {
        "items"
    });
    fs::create_dir_all(&directory).unwrap();
    fs::create_dir_all(root.join("blobs")).unwrap();
    fs::write(root.join("blobs").join(&meta.versions[0].sha256), "shared").unwrap();
    let json = directory.join(format!("{}.json", meta.id));
    fs::write(&json, serde_json::to_vec(meta).unwrap()).unwrap();
    json
}

#[test]
fn legacy_history_and_trash_survive_reopen_without_resurrecting_purged_records() {
    let root = tempfile::tempdir().unwrap();
    let live = legacy_meta(FIRST, None);
    let deleted = legacy_meta(SECOND, Some(51));
    let live_json = write_legacy(root.path(), &live);
    let deleted_json = write_legacy(root.path(), &deleted);
    let old_bytes = fs::read(&live_json).unwrap();
    let store = ArtifactStore::open(root.path(), Limits::default()).unwrap();
    assert_eq!(store.list(Some("origin")).unwrap(), [live]);
    assert_eq!(store.list_trash().unwrap(), [deleted]);
    assert_eq!(store.read(FIRST, Some(2)).unwrap().1, "shared");
    store.rename(FIRST, "Renamed").unwrap();
    store.update(FIRST, "new").unwrap();
    assert_eq!(store.cleanup(u64::MAX).unwrap(), 1);
    drop(store);
    let reopened = ArtifactStore::open(root.path(), Limits::default()).unwrap();
    assert_eq!(reopened.get(FIRST).unwrap().title, "Renamed");
    assert_eq!(reopened.read(FIRST, Some(1)).unwrap().1, "shared");
    assert_eq!(reopened.read(FIRST, None).unwrap().0.n, 3);
    assert!(reopened.list_trash().unwrap().is_empty());
    assert_eq!(fs::read(live_json).unwrap(), old_bytes);
    assert!(deleted_json.is_file());
}

#[test]
fn malformed_legacy_metadata_rolls_back_and_can_be_repaired_in_place() {
    let root = tempfile::tempdir().unwrap();
    write_legacy(root.path(), &legacy_meta(FIRST, None));
    let valid = legacy_meta(SECOND, Some(50));
    let json = write_legacy(root.path(), &valid);
    let mut invalid = valid.clone();
    invalid.versions[1].n = 3;
    fs::write(&json, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert!(matches!(
        ArtifactStore::open(root.path(), Limits::default()),
        Err(ArtifactError::BadIndex(_))
    ));
    let db = Connection::open(root.path().join(LIBRARY).join("index.sqlite3")).unwrap();
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='artifacts'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0);
    drop(db);
    invalid = valid.clone();
    invalid.id = FIRST.into();
    fs::write(&json, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert!(matches!(
        ArtifactStore::open(root.path(), Limits::default()),
        Err(ArtifactError::BadIndex(_))
    ));
    fs::write(&json, serde_json::to_vec(&valid).unwrap()).unwrap();
    let blob = root.path().join("blobs").join(&valid.versions[0].sha256);
    fs::write(&blob, "broken").unwrap();
    assert!(matches!(
        ArtifactStore::open(root.path(), Limits::default()),
        Err(ArtifactError::Corrupt(_))
    ));
    fs::write(blob, "shared").unwrap();
    let store = ArtifactStore::open(root.path(), Limits::default()).unwrap();
    assert_eq!(store.list(None).unwrap().len(), 1);
    assert_eq!(store.list_trash().unwrap(), [valid]);
}

#[test]
fn simultaneous_updates_from_two_handles_compete_for_the_last_version() {
    let root = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_versions: 2,
        ..Limits::default()
    };
    let first = ArtifactStore::open(root.path(), limits.clone()).unwrap();
    let second = ArtifactStore::open(root.path(), limits).unwrap();
    let meta = first
        .create("Shared", ArtifactKind::Html, "first", None)
        .unwrap();
    let start = Barrier::new(2);
    let write = |store: &ArtifactStore, source: &str| {
        start.wait();
        store.update(&meta.id, source)
    };
    let results = thread::scope(|scope| {
        let one = scope.spawn(|| write(&first, "left"));
        let two = scope.spawn(|| write(&second, "right"));
        [one.join().unwrap(), two.join().unwrap()]
    });
    let winner = results.iter().position(Result::is_ok).unwrap();
    assert!(matches!(
        &results[1 - winner],
        Err(ArtifactError::TooManyVersions { limit: 2 })
    ));
    let latest = first.read(&meta.id, None).unwrap();
    assert_eq!(latest.0.n, 2);
    assert_eq!(latest.1, ["left", "right"][winner]);
    assert_eq!(
        fs::read_dir(root.path().join(LIBRARY).join("blobs"))
            .unwrap()
            .count(),
        2
    );
}

#[test]
fn equal_timestamps_have_a_stable_id_tiebreaker_in_both_lists() {
    let root = tempfile::tempdir().unwrap();
    for id in [FIRST, SECOND] {
        write_legacy(root.path(), &legacy_meta(id, Some(50)));
    }
    let store = ArtifactStore::open(root.path(), Limits::default()).unwrap();
    let ids = |metas: Vec<ArtifactMeta>| metas.into_iter().map(|meta| meta.id).collect::<Vec<_>>();
    assert_eq!(ids(store.list_trash().unwrap()), [SECOND, FIRST]);
    for id in [SECOND, FIRST] {
        store.restore(id).unwrap();
    }
    assert_eq!(ids(store.list(None).unwrap()), [SECOND, FIRST]);
    assert_eq!(ids(store.list(Some("origin")).unwrap()), [SECOND, FIRST]);
}

#[test]
fn import_keeps_matching_live_and_trash_copies_and_reports_a_conflict_before_committing() {
    let root = tempfile::tempdir().unwrap();
    let live = legacy_meta(FIRST, None);
    let live_json = write_legacy(root.path(), &live);
    let mut trashed = legacy_meta(FIRST, Some(55));
    trashed.title = "different title".into();
    let trash_json = write_legacy(root.path(), &trashed);
    let error = ArtifactStore::open(root.path(), Limits::default()).unwrap_err();
    assert!(
        matches!(error, ArtifactError::BadIndex(ref message) if message.contains("conflicting live and trash"))
    );
    assert_eq!(
        serde_json::from_slice::<ArtifactMeta>(&fs::read(&live_json).unwrap()).unwrap(),
        live
    );
    assert_eq!(
        serde_json::from_slice::<ArtifactMeta>(&fs::read(&trash_json).unwrap()).unwrap(),
        trashed
    );
    trashed.title.clone_from(&live.title);
    write_legacy(root.path(), &trashed);
    let store = ArtifactStore::open(root.path(), Limits::default()).unwrap();
    assert_eq!(store.get(FIRST).unwrap(), live);
    assert!(store.list_trash().unwrap().is_empty());
    assert!(live_json.is_file() && trash_json.is_file());
}

#[test]
fn each_format_can_collect_blobs_without_invalidating_the_other_library() {
    let root = tempfile::tempdir().unwrap();
    let old = legacy_meta(FIRST, None);
    let json = write_legacy(root.path(), &old);
    let legacy_blobs = root.path().join("blobs");
    let indexed_blobs = root.path().join(LIBRARY).join("blobs");
    let shared = &old.versions[0].sha256;
    let store = ArtifactStore::open(root.path(), Limits::default()).unwrap();
    let new = store
        .create("new", ArtifactKind::Markdown, "later", None)
        .unwrap();
    assert!(indexed_blobs.join(shared).is_file());
    assert!(!legacy_blobs.join(&new.versions[0].sha256).exists());
    store.delete(FIRST).unwrap();
    assert_eq!(store.cleanup(u64::MAX).unwrap(), 1);
    assert!(!indexed_blobs.join(shared).exists());
    assert_eq!(
        fs::read_to_string(legacy_blobs.join(shared)).unwrap(),
        "shared"
    );
    assert_eq!(
        serde_json::from_slice::<ArtifactMeta>(&fs::read(&json).unwrap()).unwrap(),
        old
    );
    // The older library can independently retire its last reference under the temporary root.
    let kept = store
        .create("shared again", ArtifactKind::Markdown, "shared", None)
        .unwrap();
    fs::remove_file(json).unwrap();
    fs::remove_file(legacy_blobs.join(shared)).unwrap();
    drop(store);
    let reopened = ArtifactStore::open(root.path(), Limits::default()).unwrap();
    assert_eq!(reopened.read(&new.id, None).unwrap().1, "later");
    assert_eq!(reopened.read(&kept.id, None).unwrap().1, "shared");
}

#[cfg(windows)]
#[test]
fn library_directory_guards_reject_a_junction_without_changing_the_control_tree() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("artifacts");
    let control = temp.path().join("control");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&control).unwrap();
    fs::write(control.join("marker"), "untouched").unwrap();
    let library = root.join(LIBRARY);
    fs::create_dir(&library).unwrap();
    let linked = library.join("blobs");
    navak_win::junction::create(&linked, &control).unwrap();
    let checked = ArtifactStore::open(&root, Limits::default());
    navak_win::junction::remove(&linked).unwrap();
    assert!(checked.is_err());
    assert_eq!(fs::read_dir(&control).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(control.join("marker")).unwrap(),
        "untouched"
    );
    let store = ArtifactStore::open(&root, Limits::default()).unwrap();
    // The checked directory remains held while the library uses path-based operations.
    assert!(fs::rename(&linked, library.join("moved")).is_err());
    assert_eq!(store.cleanup(u64::MAX).unwrap(), 0);
    assert_eq!(
        fs::read_to_string(control.join("marker")).unwrap(),
        "untouched"
    );
}

#[test]
fn queued_writer_loses_its_permission_before_acquiring_sqlite() {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let store = ArtifactStore::open(dir.path(), Limits::default()).unwrap();
    let other = ArtifactStore::open(dir.path(), Limits::default()).unwrap();
    let item = store
        .create("before", ArtifactKind::Markdown, "one", None)
        .unwrap();
    let mut db = other.connection();
    let blocker = db
        .transaction_with_behavior(TransactionBehavior::Exclusive)
        .unwrap();
    let (waiting, observed) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    store
        .connection()
        .busy_handler(Some(move |count| {
            if count == 0 {
                waiting.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(5)).is_ok()
            } else {
                false
            }
        }))
        .unwrap();
    let permission = Mutex::new(true);
    thread::scope(|scope| {
        let writer = scope.spawn(|| {
            store.update_guarded(&item.id, "two", || {
                let lock = permission.lock().unwrap();
                (*lock).then_some(lock)
            })
        });
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        *permission
            .try_lock()
            .expect("waiting on SQLite held the grant") = false;
        blocker.commit().unwrap();
        release.send(()).unwrap();
        assert!(matches!(
            writer.join().unwrap(),
            Err(ArtifactError::AccessDenied)
        ));
    });
    assert_eq!(store.get(&item.id).unwrap().versions.len(), 1);
    assert!(matches!(
        store.create_guarded("late", ArtifactKind::Markdown, "three", None, || None::<()>),
        Err(ArtifactError::AccessDenied)
    ));
    assert_eq!(store.list(None).unwrap().len(), 1);
}

#[cfg(windows)]
#[test]
fn pinned_stores_publish_first_blobs_and_display_pages_without_releasing_the_directory() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("library");
    let first = ArtifactStore::open(&root, Limits::default()).unwrap();
    let second = ArtifactStore::open(&root, Limits::default()).unwrap();
    let start = Barrier::new(2);
    let (a, b) = thread::scope(|scope| {
        let a = scope.spawn(|| {
            start.wait();
            first
                .create("first", ArtifactKind::Html, "<p>one</p>", None)
                .unwrap()
        });
        start.wait();
        let b = second
            .create("second", ArtifactKind::Markdown, "two", None)
            .unwrap();
        (a.join().unwrap(), b)
    });
    let page = second.prepare_display(&a.id, None).unwrap();
    assert!(
        fs::read_to_string(page.folder.join("index.html"))
            .unwrap()
            .contains("<p>one</p>")
    );
    assert_eq!(first.read(&b.id, None).unwrap().1, "two");
    let before = root.join(LIBRARY).join("blobs");
    let moved = root.join(LIBRARY).join("relocated");
    assert_eq!(
        fs::rename(&before, &moved).unwrap_err().raw_os_error(),
        Some(32)
    );
    drop(second);
    assert_eq!(
        fs::rename(&before, &moved).unwrap_err().raw_os_error(),
        Some(32)
    );
    drop(first);
    fs::rename(&before, &moved).unwrap();
}

#[cfg(windows)]
#[test]
fn pinned_staging_replaces_only_a_requested_owned_sibling() {
    let temp = tempfile::tempdir().unwrap();
    let folder = HeldDir::open(&temp.path().join("pages"), true).unwrap();
    let dest = folder.path.join("index.html");
    let owner = folder.path.join("owner.txt");
    let other = temp.path().join("index.html");
    for path in [&dest, &owner, &other] {
        fs::write(path, "old").unwrap();
    }
    let staged = || {
        let mut f = paths::temp(&folder.path).unwrap();
        f.write_all(b"new").unwrap();
        f
    };
    assert_eq!(
        staged().persist_noclobber(&dest).unwrap_err().error.kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&dest).unwrap(), b"old");
    for refused in [&owner, &other] {
        assert_eq!(
            staged().persist(refused).unwrap_err().error.kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(fs::read(refused).unwrap(), b"old");
    }
    staged().persist(&dest).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), b"new");
    assert_eq!(fs::read_dir(&folder.path).unwrap().count(), 2);
}

#[cfg(windows)]
#[test]
fn shared_ancestor_pins_permit_owner_renames_and_refuse_a_substituted_store_path() {
    let private = tempfile::tempdir().unwrap();
    let common = private.path().join("user");
    let data = common.join("settings");
    let root = data.join("Navak").join("artifacts");
    let control = private.path().join("control");
    fs::create_dir(&control).unwrap();
    fs::write(control.join("owner.txt"), b"private").unwrap();
    let first = ArtifactStore::open(&root, Limits::default()).unwrap();
    let second = ArtifactStore::open(&root, Limits::default()).unwrap();
    for dir in [&common, &data] {
        let sibling = dir.join("owner.tmp");
        fs::write(&sibling, b"outside Navak").unwrap();
        let target = dir.join("saved.txt");
        fs::rename(&sibling, &target).unwrap();
        assert_eq!(fs::read(target).unwrap(), b"outside Navak");
        assert_eq!(
            fs::rename(dir, private.path().join("relocated"))
                .unwrap_err()
                .raw_os_error(),
            Some(32)
        );
    }
    let meta = first
        .create("verified", ArtifactKind::Html, "inside", None)
        .unwrap();
    assert_eq!(second.read(&meta.id, None).unwrap().1, "inside");
    drop((first, second));

    let moved = private.path().join("relocated");
    fs::rename(&data, &moved).unwrap();
    navak_win::junction::create(&data, &control).unwrap();
    let reopened = ArtifactStore::open(&root, Limits::default());
    navak_win::junction::remove(&data).unwrap();
    assert!(reopened.is_err());
    assert_eq!(fs::read_dir(&control).unwrap().count(), 1);
    assert_eq!(fs::read(control.join("owner.txt")).unwrap(), b"private");
    fs::rename(moved, &data).unwrap();
    let restored = ArtifactStore::open(root, Limits::default()).unwrap();
    assert_eq!(restored.read(&meta.id, None).unwrap().1, "inside");
}
