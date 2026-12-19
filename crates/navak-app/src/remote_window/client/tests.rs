use super::*;
use navak_core::model::SessionState;

#[test]
fn owner_must_choose_an_exact_https_origin() {
    for invalid in [
        "http://desk.test",
        "https://desk.test/./",
        "https://desk.test/folder/..",
        "https://desk.test//",
        "https://@desk.test",
        "https://user@desk.test",
        "https://desk.test/path",
        "https://desk.test?key=x",
        "https://desk.test#fragment",
        "https://desk.test:0",
        "https://desk.test\\@example.test",
        "https://desk.test\n",
    ] {
        assert!(Server::parse(invalid).is_none());
    }
    let same = Server::parse("https://desk.test").unwrap();
    for canonical_equivalent in [
        "https://desk.test/",
        "https://desk.test:443",
        "HTTPS://Desk.Test:443/",
    ] {
        let server = Server::parse(canonical_equivalent).unwrap();
        assert_eq!(server.address(), "https://desk.test");
        assert_eq!(server.target(), same.target());
    }
    assert!(Server::parse("https://desk.test:8443").is_some());
}

#[test]
fn a_saved_grant_belongs_to_the_origin_that_received_it() {
    let a = Server::parse("https://desk.test").unwrap();
    let other_host = Server::parse("https://another.test").unwrap();
    let other_port = Server::parse("https://desk.test:8443").unwrap();
    let grant = Grant {
        id: "a".repeat(32),
        cookie: Secret::from("b".repeat(32)),
        proof: Secret::from("c".repeat(32)),
    };
    let saved = grant.encode(&a).unwrap();
    let read = Grant::decode(&a, &saved).unwrap();
    assert_eq!(read.id, grant.id);
    for other in [other_host, other_port] {
        assert_ne!(a.target(), other.target());
        assert!(matches!(Grant::decode(&other, &saved), Err(Problem::Store)));
    }
}

#[test]
fn a_page_accepts_only_known_states_and_the_next_bounded_offset() {
    let rows = vec![json!({"title":"one\ntwo","state":"asleep"}); PAGE_SIZE as usize];
    let mut reply = json!({"sessions":rows,"next_offset":PAGE_SIZE});
    let page = Page::parse(0, &reply).unwrap();
    assert_eq!(page.next, Some(PAGE_SIZE));
    assert_eq!(page.items[0], (r"one\u{A}two".into(), SessionState::Asleep));
    reply["next_offset"] = json!(1);
    assert!(Page::parse(0, &reply).is_err());
    reply["next_offset"] = Value::Null;
    reply["sessions"][0]["state"] = json!("ready");
    assert!(Page::parse(0, &reply).is_err());
}

#[test]
fn a_claim_uses_a_fresh_public_key_for_each_comparison() {
    let a = DeviceKey::ephemeral().unwrap();
    let b = DeviceKey::ephemeral().unwrap();
    assert_ne!(a, b);
    let wire = serde_json::to_value(&a).unwrap();
    assert_eq!(DeviceKey::from_hex(wire.as_str().unwrap()), Some(a));
}

#[test]
fn the_verified_grant_must_match_the_device_protocol_and_only_read() {
    let id = "a".repeat(32);
    let mut reply = json!({"id":1,"result":{"protocol_version":navak_ipc::PROTOCOL_VERSION,"device":{"device_id":id,"scopes":["read"]}}});
    assert_eq!(verify_device(&reply, &id), Ok(()));
    assert_eq!(
        verify_device(&reply, &"b".repeat(32)),
        Err(Problem::Protocol)
    );
    for scopes in [
        json!([]),
        json!(["send"]),
        json!(["read", "send"]),
        json!(["read", "approve"]),
    ] {
        reply["result"]["device"]["scopes"] = scopes;
        assert_eq!(verify_device(&reply, &id), Err(Problem::Rights));
    }
    reply["result"]["protocol_version"]["major"] = json!(navak_ipc::PROTOCOL_VERSION.major + 1);
    assert_eq!(verify_device(&reply, &id), Err(Problem::Protocol));
}

#[test]
fn cancellation_and_a_newer_binding_preserve_the_credential() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let unique = navak_remote::DeviceId::generate(&navak_remote::OsEntropy).unwrap();
    let target = format!("NavakTest/remote-window/{unique}");
    assert!(credential::read(&target).unwrap().is_none());
    struct Clean<'a>(&'a str);
    impl Drop for Clean<'_> {
        fn drop(&mut self) {
            let _ = credential::delete(self.0);
        }
    }
    let _clean = Clean(&target);
    let first = Secret::from("initial synthetic binding".to_owned());
    let second = Secret::from("newer synthetic binding".to_owned());
    let late = Secret::from("late synthetic binding".to_owned());
    let closed = super::super::Lifetime::new();
    closed.close();
    assert!(!closed.save(&target, None, &first).unwrap());
    assert!(credential::read(&target).unwrap().is_none());
    assert!(credential::write_if_current(&target, None, &first, || true).unwrap());
    let calls = AtomicUsize::new(0);
    assert!(
        !credential::write_if_current(&target, Some(&first), &late, || calls
            .fetch_add(1, Ordering::SeqCst)
            == 0)
        .unwrap()
    );
    assert!(credential::read(&target).unwrap().unwrap().expose() == first.expose());
    assert!(credential::write_if_current(&target, Some(&first), &second, || true).unwrap());
    assert!(!credential::write_if_current(&target, Some(&first), &late, || true).unwrap());
    assert!(credential::read(&target).unwrap().unwrap().expose() == second.expose());
}
