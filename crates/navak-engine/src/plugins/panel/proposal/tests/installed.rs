use super::*;
use navak_core::{model::SessionId, outbox::OutboxState};
use navak_ipc::{Client, SessionPluginAction};

pub(super) async fn check(
    client: &Client,
    store: &Store,
    session: &SessionId,
    enabled: &PluginInfo,
    reader: &PluginInfo,
    base: &str,
    artifact: &str,
) {
    let selected = |info: &PluginInfo| PluginRequest::InSession {
        id: info.id.clone(),
        review: info.review.clone(),
        session: session.clone(),
        operation: SessionPluginAction::Command("check".into()),
    };
    let panel = PluginRequest::RenderPanel {
        id: enabled.id.clone(),
        review: enabled.review.clone(),
        panel: "count".into(),
    };
    let PluginResult::Panel { panel } = client.plugins(panel).await.unwrap() else {
        panic!("expected rendered WIT fixture")
    };
    assert_eq!(panel["root"]["text"], "denied");
    assert!(client.plugins(selected(reader)).await.is_err());
    let no_session = PluginRequest::RunCommand {
        id: enabled.id.clone(),
        review: enabled.review.clone(),
        command: "check".into(),
    };
    assert!(client.plugins(no_session).await.is_err());
    assert!(
        store
            .call(|db| db.outbox_ids_in(OutboxState::Pending))
            .await
            .unwrap()
            .is_empty()
    );
    for _ in 0..2 {
        assert!(matches!(
            client.plugins(selected(enabled)).await.unwrap(),
            PluginResult::CommandFinished
        ));
    }
    let ids = store
        .call(|db| db.outbox_ids_in(OutboxState::Pending))
        .await
        .unwrap();
    assert_eq!(ids.len(), 1);
    let id = ids.into_iter().next().unwrap();
    assert!(uuid::Uuid::parse_str(&id).is_ok_and(|u| u.to_string() == id));
    let (entry, target, steps, ready) = store
        .call(move |db| {
            Ok((
                db.outbox_entry(&id)?,
                db.artifact_publication(&id)?,
                db.outbox_log(&id)?.len(),
                db.outbox_ids_to_send()?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(entry.state, OutboxState::Pending);
    assert_eq!(entry.session_id, *session);
    assert_eq!(entry.recipient, format!("{base}/{artifact}-v1.md"));
    assert!(entry.text.contains(&entry.recipient) && !entry.text.contains("Review file"));
    assert!(target.is_none() && steps == 1 && ready.is_empty());
}
