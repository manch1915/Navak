//! Origin-bound provider keys in a disposable encrypted Linux vault.
#![cfg(target_os = "linux")]

use navak_providers::{
    AddressPolicy, ApiUrl, BoundKey, Compat, Endpoint, KeyError, ProviderKeys, Secret,
};

#[test]
fn an_origin_bound_provider_key_survives_reopen_and_keeps_its_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = tmp.path().join("vault");
    let open = || {
        ProviderKeys::with_linux_store(
            "fixture/provider/",
            navak_credentials::Store::encrypted(&vault, &[93; 32][..]).unwrap(),
        )
    };
    let endpoint = |url: &str| {
        Endpoint::new(
            Compat::Anthropic,
            ApiUrl::parse(url, AddressPolicy::default()).unwrap(),
        )
    };
    let original = endpoint("https://fixture.example");
    let other = endpoint("https://other.example");
    let value = "synthetic-provider-value";
    let key = BoundKey::entered_for(&original, Secret::from(value.to_owned())).unwrap();
    let first = open();
    first.set("example", &key).unwrap();
    let revision = first
        .get_versioned("example", original.origin())
        .unwrap()
        .unwrap()
        .1;
    drop(first);
    let reopened = open();
    let (restored, stored_revision) = reopened
        .get_versioned("example", original.origin())
        .unwrap()
        .unwrap();
    assert_eq!(stored_revision, revision);
    assert_eq!(restored.secret().expose_str(), Some(value));
    assert!(matches!(
        reopened.get("example", other.origin()),
        Err(KeyError::AddressMismatch)
    ));
    assert_eq!(reopened.stored_keys().unwrap().len(), 1);
    assert!(reopened.remove("example").unwrap());
    assert!(open().get("example", original.origin()).unwrap().is_none());
}
