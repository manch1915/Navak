//! What an update would interrupt, asked of the engine just before the confirmation.
//!
//! The installer's hook calls `navak engine prepare-update` (`install_hooks`): the engine
//! lets a running turn finish for a few seconds, then stops it, puts every session to
//! sleep and keeps the queue. The confirmation tells the user the numbers first.

use std::time::Duration;

use navak_ipc::{Client, ClientConfig, ListSessions};

/// The engine's answer, summed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Census {
    /// Sessions running a turn now: stopped if they do not end in time.
    pub running_turns: u32,
    /// Messages waiting in queues: kept and sent after the update.
    pub queued: u64,
}

/// Seconds a running turn may go on before the update stops it (the hook's wait).
pub const TURN_WAIT_SECS: u32 = 5;

/// Pages read at most; beyond them the count is a lower bound.
const MAX_PAGES: u32 = 20;
/// Sessions per page.
const PAGE: u32 = 200;
/// Time for the whole census.
const DEADLINE: Duration = Duration::from_secs(6);

/// Asks the engine on `pipe_name`; `None` when it does not answer in time.
pub async fn ask(pipe_name: &str) -> Option<Census> {
    match tokio::time::timeout(DEADLINE, read(pipe_name)).await {
        Ok(Ok(census)) => Some(census),
        Ok(Err(error)) => {
            tracing::info!(%error, "engine census for the update failed");
            None
        }
        Err(_) => None,
    }
}

async fn read(pipe_name: &str) -> Result<Census, navak_ipc::ClientError> {
    let mut config = ClientConfig::new("navak-app-update", env!("CARGO_PKG_VERSION"));
    config.pipe_name = pipe_name.to_owned();
    config.connect_timeout = Duration::from_secs(2);
    config.call_timeout = Duration::from_secs(3);
    let client = Client::connect_with(config).await?;
    let status = client.status().await?;
    let mut queued = 0u64;
    let mut offset = 0u32;
    for _ in 0..MAX_PAGES {
        let page = client
            .list_sessions(ListSessions {
                limit: PAGE,
                offset,
                ..ListSessions::default()
            })
            .await?;
        queued += page
            .sessions
            .iter()
            .map(|session| u64::from(session.queued))
            .sum::<u64>();
        let read = u32::try_from(page.sessions.len()).unwrap_or(u32::MAX);
        offset = offset.saturating_add(read);
        if read == 0 || u64::from(offset) >= page.total {
            break;
        }
    }
    Ok(Census {
        running_turns: status.sessions.active,
        queued,
    })
}
