//! Disposable credentials only. These tests never connect to the session bus.
#![cfg(target_os = "linux")]

use navak_credentials::{Error, MAX_SECRET_LEN, Secret, Store};
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;
use std::process::Command;

const KEY: [u8; 32] = [63; 32];
const TOKEN: &[u8] = b"disposable-sample-value\0\nnot-a-real-credential";
fn store(path: &Path) -> Result<Store, Error> {
    Store::encrypted(path, &KEY[..])
}

#[test]
fn replacement_reopen_delete_and_ciphertext() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("vault");
    let first = store(&path).unwrap();
    let value = Secret::new(TOKEN.to_vec());
    assert_eq!(
        format!("{value:?} {value}"),
        "Secret([REDACTED]) [REDACTED]"
    );
    first.write("scope/item", &value).unwrap();
    let old = first.read_versioned("scope/item").unwrap().unwrap();
    assert_eq!(old.0.expose(), TOKEN);
    let before = fs::read(path.join("vault.bin")).unwrap();
    first.write("scope/item", &value).unwrap();
    let second = store(&path).unwrap();
    let copied = second.read_versioned("scope/item").unwrap().unwrap();
    assert_eq!(copied.0.expose(), TOKEN);
    assert_ne!(copied.1, old.1);
    assert_ne!(fs::read(path.join("vault.bin")).unwrap(), before);
    assert_eq!(second.list("scope/").unwrap(), ["scope/item"]);
    assert!(second.list("other/").unwrap().is_empty());
    for entry in fs::read_dir(&path).unwrap() {
        let entry = entry.unwrap();
        assert_eq!(entry.metadata().unwrap().permissions().mode() & 0o077, 0);
        let raw = fs::read(entry.path()).unwrap();
        for needle in [TOKEN, KEY.as_slice(), b"scope/item".as_slice()] {
            assert!(!raw.windows(needle.len()).any(|s| s == needle));
        }
    }
    assert!(second.delete("scope/item").unwrap());
    assert!(!second.delete("scope/item").unwrap());
    let wrong = Store::encrypted(&path, &[5; 32][..]).unwrap();
    assert!(matches!(wrong.list("scope/"), Err(Error::Damaged)));
}

#[test]
fn wrong_key_corruption_and_limits_never_replace_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("vault");
    let good = store(&path).unwrap();
    let file = path.join("vault.bin");
    good.write("name", &Secret::from(TOKEN.to_vec())).unwrap();
    let original = fs::read(&file).unwrap();
    let bad = Store::encrypted(&path, &[4; 32][..]).unwrap();
    assert!(matches!(
        bad.write("other", &Secret::from(vec![])),
        Err(Error::Damaged)
    ));
    assert_eq!(fs::read(&file).unwrap(), original);
    assert!(matches!(
        good.write("name", &Secret::from(vec![0; MAX_SECRET_LEN + 1])),
        Err(Error::Limit)
    ));
    assert_eq!(fs::read(&file).unwrap(), original);
    let mut corrupt = original;
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&file, &corrupt).unwrap();
    assert!(matches!(good.delete("name"), Err(Error::Damaged)));
    assert_eq!(fs::read(file).unwrap(), corrupt);
    assert!(Store::encrypted(&path, &[0; 31][..]).is_err());
    assert!(Store::encrypted(&path, &[0; 33][..]).is_err());
}

#[test]
fn links_and_shared_directories_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("vault");
    let backend = store(&path).unwrap();
    let outside = tmp.path().join("outside");
    fs::write(&outside, b"unrelated").unwrap();
    symlink(&outside, path.join("vault.bin")).unwrap();
    assert!(backend.write("name", &Secret::from(vec![])).is_err());
    assert_eq!(fs::read(outside).unwrap(), b"unrelated");
    let shared = tmp.path().join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Store::encrypted(&shared, &KEY[..]).is_err());
}

#[test]
fn a_missing_desktop_bus_does_not_create_a_file_vault() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("portable");
    let address = format!("unix:path={}", tmp.path().join("absent-bus").display());
    let child = Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("NAVAK_TEST_MISSING_BUS", "1")
        .env("NAVAK_HOME", &home)
        .env("HOME", tmp.path())
        .env("DBUS_SESSION_BUS_ADDRESS", address)
        .args(["missing_bus_worker", "--exact", "--test-threads=1"])
        .status()
        .unwrap();
    assert!(child.success());
    assert!(!home.join("data/credentials/vault.bin").exists());
}

#[test]
fn missing_bus_worker() {
    if std::env::var_os("NAVAK_TEST_MISSING_BUS").is_none() {
        return;
    }
    assert!(matches!(
        Store::default().list("fixture/"),
        Err(Error::Unavailable)
    ));
}

#[test]
fn an_oversized_snapshot_is_left_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("vault");
    let handle = store(&path).unwrap();
    handle.write("item", &Secret::new(vec![1])).unwrap();
    let file = path.join("vault.bin");
    let oversized = 5 * 1024 * 1024;
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(oversized)
        .unwrap();
    assert!(matches!(handle.read_versioned("item"), Err(Error::Limit)));
    assert!(matches!(
        handle.write("item", &Secret::new(vec![2])),
        Err(Error::Limit)
    ));
    assert_eq!(fs::metadata(file).unwrap().len(), oversized);
}

#[test]
fn a_published_snapshot_cannot_silently_disappear_or_cross_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let left = tmp.path().join("left");
    let right = tmp.path().join("right");
    let a = store(&left).unwrap();
    let b = store(&right).unwrap();
    a.write("a", &Secret::new(vec![1])).unwrap();
    b.write("b", &Secret::new(vec![2])).unwrap();
    fs::copy(left.join("vault.bin"), right.join("vault.bin")).unwrap();
    assert!(matches!(b.list("b"), Err(Error::Damaged)));
    fs::remove_file(left.join("vault.bin")).unwrap();
    assert!(matches!(
        a.write("new", &Secret::new(vec![3])),
        Err(Error::Damaged)
    ));
    let wrong = Store::encrypted(&left, &[39; 32][..]).unwrap();
    assert!(matches!(
        wrong.write("new", &Secret::new(vec![3])),
        Err(Error::Damaged)
    ));
    assert!(!left.join("vault.bin").exists());
}

#[test]
fn first_publication_recovery_authenticates_the_snapshot_before_marking_it() {
    use std::os::unix::fs::FileExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("source");
    store(&dir)
        .unwrap()
        .write("key", &Secret::new(vec![5]))
        .unwrap();
    let guard = fs::OpenOptions::new()
        .write(true)
        .open(dir.join("profile.guard"))
        .unwrap();
    let offset = guard.metadata().unwrap().len() - 1;
    guard.write_all_at(&[0], offset).unwrap();
    let wrong = Store::encrypted(&dir, &[38; 32][..]).unwrap();
    assert!(matches!(wrong.list("key"), Err(Error::Damaged)));
    assert_eq!(
        fs::read(dir.join("profile.guard")).unwrap().last(),
        Some(&0)
    );
    let renamed = tmp.path().join("same-physical-profile");
    fs::rename(&dir, &renamed).unwrap();
    let reopened = store(&renamed).unwrap();
    assert_eq!(reopened.records("key").unwrap().len(), 1);
    assert_eq!(
        fs::read(renamed.join("profile.guard")).unwrap().last(),
        Some(&1)
    );
}

#[test]
fn a_long_lived_handle_rechecks_directory_permissions_and_guard_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("vault");
    let handle = store(&dir).unwrap();
    handle.write("name", &Secret::from(vec![1])).unwrap();
    let original = fs::read(dir.join("vault.bin")).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(handle.list("name").is_err());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let guard = dir.join("profile.guard");
    let archived = dir.join("original");
    fs::rename(&guard, &archived).unwrap();
    fs::copy(&archived, &guard).unwrap();
    assert!(handle.write("name", &Secret::from(vec![2])).is_err());
    assert_eq!(fs::read(dir.join("vault.bin")).unwrap(), original);
}

#[test]
fn separate_processes_keep_every_committed_record() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("vault");
    let mut children = Vec::new();
    for number in 0..3 {
        children.push(
            Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .env("NAVAK_TEST_VAULT", &path)
                .env("NAVAK_TEST_NUMBER", number.to_string())
                .args(["worker", "--exact", "--test-threads=1"])
                .spawn()
                .unwrap(),
        );
    }
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let backend = store(&path).unwrap();
    assert_eq!(backend.list("worker/").unwrap().len(), 12);
    for number in 0..3 {
        for item in 0..4 {
            let name = format!("worker/{number}/{item}");
            assert_eq!(
                backend.read_versioned(&name).unwrap().unwrap().0.expose(),
                TOKEN
            );
        }
    }
}

#[test]
fn worker() {
    let Some(path) = std::env::var_os("NAVAK_TEST_VAULT") else {
        return;
    };
    let number = std::env::var("NAVAK_TEST_NUMBER").unwrap();
    let backend = store(Path::new(&path)).unwrap();
    for item in 0..4 {
        backend
            .write(
                &format!("worker/{number}/{item}"),
                &Secret::new(TOKEN.to_vec()),
            )
            .unwrap();
    }
}

#[test]
fn skiff_vault_import_keeps_source_and_new_targets_independent() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let dest = temp.path().join("destination");
    let keys = temp.path().join("keys");
    fs::create_dir(&keys).unwrap();
    let key = keys.join("navak-vault-key");
    fs::write(&key, KEY).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let old = store(&source.join("credentials")).unwrap();
    old.write("Skiff/provider/demo/key", &Secret::new(TOKEN.to_vec()))
        .unwrap();
    let before = fs::read(source.join("credentials/vault.bin")).unwrap();

    let status = Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("NAVAK_TEST_IMPORT", temp.path())
        .env("NAVAK_CREDENTIAL_BACKEND", "encrypted-file")
        .env("CREDENTIALS_DIRECTORY", keys)
        .args(["vault_import_worker", "--exact", "--test-threads=1"])
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        fs::read(source.join("credentials/vault.bin")).unwrap(),
        before
    );
    let new = store(&dest.join("credentials")).unwrap();
    assert_eq!(
        new.read_versioned("Navak/provider/demo/key")
            .unwrap()
            .unwrap()
            .0
            .expose(),
        TOKEN
    );
    assert!(new.delete("Navak/provider/demo/key").unwrap());
    assert_eq!(
        old.read_versioned("Skiff/provider/demo/key")
            .unwrap()
            .unwrap()
            .0
            .expose(),
        TOKEN
    );
}

#[test]
fn vault_import_worker() {
    if let Some(root) = std::env::var_os("NAVAK_TEST_IMPORT") {
        let root = Path::new(&root);
        let dest = store(&root.join("destination/credentials")).unwrap();
        dest.write("Navak/provider/unmapped/key", &Secret::new(TOKEN.to_vec()))
            .unwrap();
        assert!(matches!(
            navak_credentials::import_profile(
                &root.join("source"),
                &root.join("destination"),
                "Skiff/",
                "Navak/"
            ),
            Err(Error::Invalid)
        ));
        assert!(
            dest.read_versioned("Navak/provider/demo/key")
                .unwrap()
                .is_none()
        );
        dest.delete("Navak/provider/unmapped/key").unwrap();
        for _ in 0..2 {
            navak_credentials::import_profile(
                &root.join("source"),
                &root.join("destination"),
                "Skiff/",
                "Navak/",
            )
            .unwrap();
        }
    }
}
