//! Keeps clients of the session list up to date with `summary.*` events.
//!
//! The source is the store itself, not the session manager's announcements:
//! the store reports every change of the list revision, whoever wrote it, and
//! this task then reads every row changed since the last revision it
//! published. A writer that forgets to announce a change therefore cannot
//! hide it from the list. Events go out in increasing revision order, each
//! with the revision of its own change, so a client that received the event
//! at revision `r` has every change up to `r` (see `docs/ipc.md`).

use navak_ipc::{Event, EventBus};
use navak_store::{ListChange, Store};
use tokio::sync::watch;

/// More changes than this at once (an import of the agents' history) are
/// announced as one `summary.reset`: re-reading the list is cheaper for the
/// client than thousands of events.
const MAX_EVENTS: usize = 200;

/// The events for every change after revision `since`, and the revision
/// they bring the list to.
async fn events_since(store: &Store, since: u64) -> Result<(Vec<Event>, u64), navak_store::Error> {
    let changes = store
        .call(move |db| db.list_changes_since(since, MAX_EVENTS))
        .await?;
    let events = match changes.changes {
        Some(changes) => changes.into_iter().map(to_event).collect(),
        None => vec![Event::SummaryReset {
            revision: changes.revision,
        }],
    };
    Ok((events, changes.revision))
}

fn to_event(change: ListChange) -> Event {
    match change {
        ListChange::Changed { revision, summary } => Event::SummaryChanged {
            revision,
            summary: Box::new(summary),
        },
        ListChange::Removed {
            revision,
            session_id,
        } => Event::SummaryRemoved {
            revision,
            session_id,
        },
    }
}

/// Runs until the store closes.
pub(crate) async fn run(mut revisions: watch::Receiver<u64>, bus: EventBus, store: Store) {
    let mut published = *revisions.borrow_and_update();
    while revisions.changed().await.is_ok() {
        let now = *revisions.borrow_and_update();
        // Nobody shows the list: nothing to send. A client that subscribes
        // later reads the list first and gets the changes after that.
        if !bus.has_summary_subscribers() {
            published = now;
            continue;
        }
        match events_since(&store, published).await {
            Ok((events, revision)) => {
                for event in &events {
                    bus.publish(event);
                }
                published = revision;
            }
            // Tried again with the next change; until then the client's
            // revision check after a reconnect still sees the difference.
            Err(err) => tracing::warn!(%err, "could not read the changes of the session list"),
        }
    }
}

#[cfg(test)]
mod tests {
    use navak_core::model::{AgentKind, NewSession, SessionClass, SessionId};
    use navak_store::Db;

    use super::*;

    fn new() -> NewSession {
        NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: r"C:\p".to_owned(),
            title: Some("t".to_owned()),
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        }
    }

    fn revision_of(event: &Event) -> u64 {
        match event {
            Event::SummaryChanged { revision, .. }
            | Event::SummaryRemoved { revision, .. }
            | Event::SummaryReset { revision } => *revision,
            other => panic!("not a list event: {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_event_should_carry_the_revision_of_its_own_change() {
        let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
        let x = store
            .call(move |db| db.create_session(&new()))
            .await
            .unwrap();
        let y = store
            .call(move |db| db.create_session(&new()))
            .await
            .unwrap();
        let start = store.call(|db| db.list_revision()).await.unwrap();
        let (xi, yi) = (x.id.clone(), y.id.clone());
        let x_rev = store
            .call(move |db| {
                db.set_session_pinned(&xi, true)?;
                db.list_revision()
            })
            .await
            .unwrap();
        store
            .call(move |db| db.set_session_pinned(&yi, true).map(|_| ()))
            .await
            .unwrap();

        let (events, _) = events_since(&store, start).await.unwrap();
        let event = &events[0];

        assert!(
            matches!(event, Event::SummaryChanged { revision, summary }
                if *revision == x_rev && summary.id == x.id),
            "X changed at {x_rev}: {event:?}"
        );
    }

    #[tokio::test]
    async fn events_should_rise_in_revision_and_reach_the_store_revision() {
        let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
        let start = store.call(|db| db.list_revision()).await.unwrap();
        let a = store
            .call(move |db| db.create_session(&new()))
            .await
            .unwrap();
        let b = store
            .call(move |db| db.create_session(&new()))
            .await
            .unwrap();
        let (ai, bi) = (a.id.clone(), b.id.clone());
        store
            .call(move |db| {
                db.record_turn_end(&ai, None, Some("x"), 5)?;
                db.delete_session(&bi)?;
                db.set_session_pinned(&ai, true).map(|_| ())
            })
            .await
            .unwrap();

        let (events, revision) = events_since(&store, start).await.unwrap();
        let revisions: Vec<u64> = events.iter().map(revision_of).collect();
        let mut sorted = revisions.clone();
        sorted.sort_unstable();
        sorted.dedup();

        assert_eq!(
            (
                revisions == sorted,
                revisions.last().copied(),
                matches!(&events[0], Event::SummaryRemoved { session_id, .. } if *session_id == SessionId(b.id.0.clone()))
            ),
            (true, Some(revision), true)
        );
    }

    #[tokio::test]
    async fn a_burst_of_changes_should_become_one_reset() {
        let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
        store
            .call(|db| {
                for _ in 0..=MAX_EVENTS {
                    db.create_session(&new())?;
                }
                Ok(())
            })
            .await
            .unwrap();

        let (events, revision) = events_since(&store, 0).await.unwrap();

        assert_eq!(events, vec![Event::SummaryReset { revision }]);
    }
}
