//! Signature and rules of `latest.json`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use common::{Spec, TestKey, keys, policy};
use navak_update::{KeySlot, ManifestError, NameError, verify_manifest};

const URL: &str = "https://example.invalid/Navak-0.2.0-win-x64.zip";

fn spec() -> Spec {
    Spec::new(URL, b"package bytes")
}

#[test]
fn valid_signature_is_accepted() {
    let key = TestKey::generate();
    let json = spec().json();
    let manifest = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .expect("valid manifest");
    assert_eq!(manifest.version().to_string(), "0.2.0");
    assert_eq!(manifest.channel(), "stable");
    assert_eq!(manifest.signed_by(), KeySlot::Primary);
    assert_eq!(manifest.package().url, URL);
    assert_eq!(manifest.package().size, 13);
    assert_eq!(manifest.files().len(), 1);
    assert_eq!(manifest.notes(), Some("Test release"));
}

#[test]
fn tampered_manifest_is_rejected() {
    let key = TestKey::generate();
    let json = spec().json();
    let signature = key.sign(&json);
    // Same structure, the package now points elsewhere.
    let tampered = String::from_utf8(json)
        .unwrap()
        .replace("example.invalid", "attacker.invalid")
        .into_bytes();
    let err = verify_manifest(&tampered, &signature, &keys(&key, None), &policy("0.1.0"))
        .expect_err("altered manifest must fail");
    assert!(matches!(err, ManifestError::BadSignature), "{err:?}");
}

#[test]
fn tampered_hash_is_rejected_with_backup_key_configured() {
    let key = TestKey::generate();
    let backup = TestKey::generate();
    let mut altered = spec();
    let json = altered.json();
    let signature = key.sign(&json);
    altered.sha256 = common::sha256_hex(b"other bytes");
    let err = verify_manifest(
        &altered.json(),
        &signature,
        &keys(&key, Some(&backup)),
        &policy("0.1.0"),
    )
    .expect_err("altered hash must fail");
    assert!(matches!(err, ManifestError::BadSignature), "{err:?}");
}

#[test]
fn foreign_key_is_rejected() {
    let ours = TestKey::generate();
    let backup = TestKey::generate();
    let theirs = TestKey::generate();
    let json = spec().json();
    let err = verify_manifest(
        &json,
        &theirs.sign(&json),
        &keys(&ours, Some(&backup)),
        &policy("0.1.0"),
    )
    .expect_err("foreign key must fail");
    assert!(matches!(err, ManifestError::UntrustedKey), "{err:?}");
}

#[test]
fn unsigned_bytes_are_not_parsed() {
    let key = TestKey::generate();
    let json = spec().json();
    let signature = key.sign(&json);
    // Not even JSON: the error must be about the signature, not the format.
    let err = verify_manifest(
        b"{ not json",
        &signature,
        &keys(&key, None),
        &policy("0.1.0"),
    )
    .expect_err("garbage must fail");
    assert!(matches!(err, ManifestError::BadSignature), "{err:?}");
    let err = verify_manifest(
        &json,
        "not a signature",
        &keys(&key, None),
        &policy("0.1.0"),
    )
    .expect_err("missing signature must fail");
    assert!(matches!(err, ManifestError::SignatureFormat(_)), "{err:?}");
}

#[test]
fn unsupported_signature_container_and_algorithm_are_refused_before_json_parsing() {
    let key = TestKey::generate();
    let bytes = b"not JSON";
    let valid = key.sign(bytes);
    let mut unsupported_tag = valid.clone();
    let packet = unsupported_tag.find('\n').unwrap() + 1;
    unsupported_tag.replace_range(packet..packet + 1, "A");
    // The public signature from upstream's Windows release tests the real envelope.
    // https://github.com/jedisct1/minisign/releases/tag/2.0.0
    let official = include_str!("../fixtures/minisign-2.0.0-win64.zip.minisig2");
    for signature in [
        official,
        &unsupported_tag,
        &format!("{valid}another signature record\n"),
    ] {
        let err =
            verify_manifest(bytes, signature, &keys(&key, None), &policy("0.1.0")).unwrap_err();
        assert!(matches!(err, ManifestError::SignatureFormat(_)), "{err}");
        assert!(err.to_string().contains("prehashed Ed25519 (ED) .minisig"));
    }
}

#[test]
fn legacy_signature_is_refused() {
    let key = TestKey::generate();
    let json = spec().json();
    let err = verify_manifest(
        &json,
        &key.sign_legacy(&json),
        &keys(&key, None),
        &policy("0.1.0"),
    )
    .expect_err("legacy signature must fail");
    assert!(matches!(err, ManifestError::SignatureFormat(_)), "{err:?}");
}

#[test]
fn version_not_newer_is_rejected() {
    let key = TestKey::generate();
    let json = spec().json();
    let signature = key.sign(&json);
    for current in ["0.2.0", "0.3.0", "1.0.0"] {
        let err = verify_manifest(&json, &signature, &keys(&key, None), &policy(current))
            .expect_err("not newer must fail");
        assert!(
            matches!(err, ManifestError::NotNewer { .. }),
            "{current}: {err:?}"
        );
    }
    // A pre-release of the running version is older than it.
    let mut pre = spec();
    pre.version = "0.2.0-rc.1".into();
    let json = pre.json();
    let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.2.0"))
        .expect_err("pre-release of current must fail");
    assert!(matches!(err, ManifestError::NotNewer { .. }), "{err:?}");
}

#[test]
fn expired_manifest_is_rejected() {
    let key = TestKey::generate();
    let mut old = spec();
    old.expires = "2026-12-03T23:59:59Z".into();
    let json = old.json();
    let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .expect_err("expired must fail");
    assert!(matches!(err, ManifestError::Expired(_)), "{err:?}");

    // Expiring exactly now is already expired.
    old.expires = "2026-12-04T00:00:00Z".into();
    let json = old.json();
    let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .expect_err("expiring now must fail");
    assert!(matches!(err, ManifestError::Expired(_)), "{err:?}");

    // Expiry not after publication.
    let mut odd = spec();
    odd.expires = odd.pub_date.clone();
    let json = odd.json();
    let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .expect_err("expiry before publication must fail");
    assert!(matches!(err, ManifestError::Expired(_)), "{err:?}");

    let mut bad = spec();
    bad.expires = "2027-01-01".into();
    let json = bad.json();
    let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .expect_err("bad date must fail");
    assert!(matches!(err, ManifestError::Date(_)), "{err:?}");
}

#[test]
fn backup_key_takes_over() {
    let primary = TestKey::generate();
    let backup = TestKey::generate();
    let json = spec().json();
    let signature = backup.sign(&json);
    let manifest = verify_manifest(
        &json,
        &signature,
        &keys(&primary, Some(&backup)),
        &policy("0.1.0"),
    )
    .expect("backup-signed manifest");
    assert_eq!(manifest.signed_by(), KeySlot::Backup);

    // Without the backup key configured, the same release is untrusted.
    let err = verify_manifest(&json, &signature, &keys(&primary, None), &policy("0.1.0"))
        .expect_err("backup key not configured");
    assert!(matches!(err, ManifestError::UntrustedKey), "{err:?}");
}

#[test]
fn other_channel_is_rejected() {
    let key = TestKey::generate();
    let mut beta = spec();
    beta.channel = "beta".into();
    let json = beta.json();
    let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .expect_err("other channel must fail");
    match err {
        ManifestError::Channel { expected, found } => {
            assert_eq!(expected, "stable");
            assert_eq!(found, "beta");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn unsafe_names_and_bad_hashes_are_rejected_even_when_signed() {
    let key = TestKey::generate();
    for (name, reason) in [
        ("..\\..\\navak.exe", NameError::Character),
        ("C:\\Windows\\x.exe", NameError::Character),
        ("pkg.zip:stream", NameError::Character),
        ("CON.zip", NameError::Device),
    ] {
        let mut s = spec();
        s.name = name.into();
        let json = s.json();
        let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
            .expect_err("unsafe name must fail");
        assert!(
            matches!(&err, ManifestError::FileName { reason: r, .. } if *r == reason),
            "{name}: {err:?}"
        );
    }
    let mut s = spec();
    s.sha256 = "ABCDEF".into();
    let json = s.json();
    let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .expect_err("bad hash must fail");
    assert!(matches!(err, ManifestError::Digest(_)), "{err:?}");
}

#[test]
fn unknown_format_and_fields_are_rejected() {
    let key = TestKey::generate();
    let mut value: serde_json::Value = serde_json::from_slice(&spec().json()).unwrap();
    value["format"] = 2.into();
    let json = value.to_string().into_bytes();
    let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .expect_err("format 2 must fail");
    assert!(
        matches!(err, ManifestError::UnsupportedFormat(2)),
        "{err:?}"
    );

    let mut value: serde_json::Value = serde_json::from_slice(&spec().json()).unwrap();
    value["package"]["run_after"] = "cmd.exe".into();
    let json = value.to_string().into_bytes();
    let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .expect_err("unknown field must fail");
    assert!(matches!(err, ManifestError::Format(_)), "{err:?}");
}

#[test]
fn oversized_input_is_refused_before_the_signature() {
    let key = TestKey::generate();
    let big = vec![b' '; navak_update::MAX_MANIFEST_BYTES + 1];
    let err = verify_manifest(&big, &key.sign(&big), &keys(&key, None), &policy("0.1.0"))
        .expect_err("oversized must fail");
    assert!(matches!(err, ManifestError::TooLarge), "{err:?}");
}

#[test]
fn invalid_public_key_is_reported() {
    assert!(matches!(
        navak_update::TrustedKey::from_base64("not-a-key"),
        Err(ManifestError::Key(_))
    ));
}

#[test]
fn a_clock_well_before_publication_is_refused() {
    let key = TestKey::generate();
    let json = spec().json();
    let signature = key.sign(&json);
    let check = |seconds: u64| {
        let mut at = policy("0.1.0");
        at.now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        verify_manifest(&json, &signature, &keys(&key, None), &at)
    };
    // Published 2026-12-01T00:00:00Z; 2026-12-31T23:59:59Z is the last valid second.
    let published = 1_796_083_200;
    let last = 1_798_761_599;

    let early = check(published - 30 * 86_400).expect_err("a clock a month early must fail");
    assert!(matches!(early, ManifestError::Expired(_)), "{early:?}");
    assert!(check(published).is_ok());
    // A small skew of the client clock is tolerated.
    assert!(check(published - 3_600).is_ok());
    assert!(check(last).is_ok());
    let late = check(last + 1).expect_err("expiring now must fail");
    assert!(matches!(late, ManifestError::Expired(_)), "{late:?}");
}

#[test]
fn build_metadata_alone_is_not_newer() {
    let key = TestKey::generate();
    for (offered, current) in [
        ("0.2.0+b", "0.2.0+a"),
        ("0.2.0+a", "0.2.0+b"),
        ("0.2.0+1", "0.2.0"),
    ] {
        let mut same = spec();
        same.version = offered.into();
        let json = same.json();
        let err = verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy(current))
            .expect_err("equal precedence must fail");
        assert!(
            matches!(err, ManifestError::NotNewer { .. }),
            "{offered} over {current}: {err:?}"
        );
    }
    let mut patch = spec();
    patch.version = "0.2.1+a".into();
    let json = patch.json();
    assert!(
        verify_manifest(
            &json,
            &key.sign(&json),
            &keys(&key, None),
            &policy("0.2.0+b")
        )
        .is_ok()
    );
}
