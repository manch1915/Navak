use super::*;
use crate::artifacts::publication::read_test_webdav_request;
use crate::outbox::Outbox;
use navak_core::{
    model::SessionId,
    outbox::{OutboxActor, OutboxCheck, OutboxState, OutboxStep},
};
use navak_ipc::{Client, DecideOutbox, OutboxDecision, SessionPluginAction};
use tokio::{io::AsyncWriteExt as _, net::TcpListener};

pub(super) async fn publish(
    client: &Client,
    store: &Store,
    outbox: &Outbox,
    session: &SessionId,
    enabled: &PluginInfo,
    listener: std::net::TcpListener,
    artifact: &str,
) {
    let ids = store
        .call(|db| db.outbox_ids_in(OutboxState::Pending))
        .await
        .unwrap();
    let [id] = ids.as_slice() else {
        panic!("expected the one card created by the WIT command")
    };
    let cid = id.clone();
    let card = store.call(move |db| db.outbox_entry(&cid)).await.unwrap();
    let decide = DecideOutbox {
        id: id.clone(),
        decision: OutboxDecision::Approve,
        operation_id: uuid::Uuid::new_v4().to_string(),
        expected_revision: Some(card.revision),
    };
    let listener = Arc::new(TcpListener::from_std(listener).unwrap());
    // The ordinary publication policy requires a desktop decision. A generic
    // owner call does not grant it, even for a valid, still-pending WIT receipt.
    assert!(
        outbox
            .decide_from_peer(decide.clone(), false)
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );

    let upload = Arc::clone(&listener);
    let destination = format!("/dav/{artifact}-v1.md");
    let expected_url = format!("http://{}{destination}", listener.local_addr().unwrap());
    assert_eq!(card.recipient, expected_url);
    let observer = tokio::spawn(async move {
        let (mut socket, peer) = upload.accept().await.unwrap();
        assert!(peer.ip().is_loopback());
        let (head, bytes) = read_test_webdav_request(&mut socket).await;
        assert!(head.starts_with(&format!("PUT {destination} HTTP/1.1\r\n")));
        socket
            .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        bytes
    });
    // Same explicit owner-decision entry point as the native publication test.
    assert!(
        !outbox
            .decide_from_peer(decide.clone(), true)
            .await
            .unwrap()
            .already_done
    );
    let uploaded = tokio::time::timeout(Duration::from_secs(15), observer)
        .await
        .unwrap()
        .unwrap();
    assert!(uploaded == b"A local body.");
    let sent = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let cid = id.clone();
            let entry = store.call(move |db| db.outbox_entry(&cid)).await.unwrap();
            if !matches!(entry.state, OutboxState::Approved | OutboxState::Sending) {
                break entry;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(sent.state, OutboxState::Sent);
    let receipt = sent.result.unwrap();
    assert_eq!(receipt.check, OutboxCheck::UploadAccepted);
    assert_eq!(receipt.output_tail, expected_url);

    assert!(
        outbox
            .decide_from_peer(decide, true)
            .await
            .unwrap()
            .already_done
    );
    let same = PluginRequest::InSession {
        id: enabled.id.clone(),
        review: enabled.review.clone(),
        session: session.clone(),
        operation: SessionPluginAction::Command("check".into()),
    };
    assert!(client.plugins(same).await.is_err());
    let cid = id.clone();
    let (journal, pending, ready) = store
        .call(move |db| {
            Ok((
                db.outbox_log(&cid)?,
                db.outbox_ids_in(OutboxState::Pending)?,
                db.outbox_ids_to_send()?,
            ))
        })
        .await
        .unwrap();
    assert!(pending.is_empty() && ready.is_empty());
    assert_eq!(
        journal
            .iter()
            .filter(
                |record| record.step == OutboxStep::Approve && record.actor == OutboxActor::Owner
            )
            .count(),
        1
    );
    assert_eq!(
        journal
            .iter()
            .filter(|record| record.step == OutboxStep::Send)
            .count(),
        1
    );
    assert_eq!(
        journal
            .iter()
            .filter(|record| record.step == OutboxStep::Sent)
            .count(),
        1
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err()
    );
}
