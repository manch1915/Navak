//! Validation and wire-size limits for publication proposals from plugins.

use navak_plugins::outbox_propose::{InputError, Proposal};
use serde_json::json;

fn publication() -> Proposal {
    Proposal {
        kind: "artifact_publish".into(),
        summary: "Опубликовать отчёт".into(),
        payload_json: "{}".into(),
    }
}

#[test]
fn field_budgets_count_bytes_and_fit_the_private_pipe_after_json_escaping() {
    let mut p = publication();
    p.summary = "я".repeat(512);
    p.payload_json = format!("{{\"text\":\"{}\"}}", "a".repeat(64 * 1024 - 11));
    assert_eq!(p.payload_json.len(), 64 * 1024);
    assert_eq!(p.validate(), Ok(()));
    // Escaping a control byte takes six bytes. The engine independently parses
    // the payload; even invalid guest data must fit the outer transport frame.
    p.payload_json = "\0".repeat(64 * 1024);
    let wire = serde_json::to_vec(&json!({"kind":"outbox_propose","request": &p})).unwrap();
    assert!(wire.len() <= 512 * 1024);
    p.payload_json.push('x');
    assert_eq!(p.validate(), Err(InputError::Limit));
    p.payload_json = "{}".into();
    p.summary.push('я');
    assert_eq!(p.validate(), Err(InputError::Limit));
    p.summary = "File".into();
    p.kind = "x".repeat(65);
    assert_eq!(p.validate(), Err(InputError::Limit));
}

#[test]
fn blank_or_multiline_labels_and_unknown_envelope_fields_are_rejected() {
    for bad in ["", "   ", "line\nbreak", "a\0b"] {
        let mut p = publication();
        p.summary = bad.into();
        assert_eq!(p.validate(), Err(InputError::Denied));
    }
    for bad in [
        "",
        "artifact publish",
        "ARTIFACT_PUBLISH",
        "artifact\tpublish",
    ] {
        let mut p = publication();
        p.kind = bad.into();
        assert_eq!(p.validate(), Err(InputError::Denied));
    }
    let mut p = publication();
    p.payload_json = " \t ".into();
    assert_eq!(p.validate(), Err(InputError::Denied));
    assert!(
        serde_json::from_value::<Proposal>(json!({
            "kind":"artifact_publish", "summary":"File", "payload_json":"{}", "approved":true
        }))
        .is_err()
    );
}
