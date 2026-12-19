//! Keeps the index of the agent's own history fresh.

use std::time::Duration;

use navak_ipc::RescanSummary;
use navak_sessions::{RescanStats, SessionManager};

/// Delay before the first rescan: long enough not to compete with the
/// engine's start or the first client, short enough that a new client soon
/// sees fresh history.
pub(crate) const FIRST_RESCAN_DELAY: Duration = Duration::from_secs(3);

/// The protocol's view of a rescan.
pub(crate) fn summary(stats: &RescanStats) -> RescanSummary {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    RescanSummary {
        scanned: count(stats.read + stats.unchanged_files),
        added: count(stats.import.inserted),
        updated: count(stats.import.updated),
    }
}

/// Rescans once after `first_delay`, then every `every` (never when `None`).
/// Runs until aborted; failures are logged and retried on the next tick.
pub(crate) async fn run(manager: SessionManager, first_delay: Duration, every: Option<Duration>) {
    tokio::time::sleep(first_delay).await;
    rescan(&manager).await;
    let Some(every) = every else {
        return;
    };
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    // A tick missed while the machine slept is not worth catching up on.
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        rescan(&manager).await;
    }
}

async fn rescan(manager: &SessionManager) {
    let started = std::time::Instant::now();
    match manager.rescan_history().await {
        Ok(stats) => tracing::info!(
            read = stats.read,
            unchanged = stats.unchanged_files,
            added = stats.import.inserted,
            updated = stats.import.updated,
            failed = stats.failed,
            took_ms = started.elapsed().as_millis(),
            "history rescanned"
        ),
        Err(err) => tracing::warn!(%err, "history rescan failed"),
    }
}

#[cfg(test)]
mod tests {
    use navak_store::ImportStats;

    use super::*;

    #[test]
    fn summary_should_count_unchanged_files_as_scanned() {
        let stats = RescanStats {
            read: 2,
            unchanged_files: 5,
            import: ImportStats {
                inserted: 1,
                updated: 1,
                unchanged: 0,
            },
            ..RescanStats::default()
        };

        assert_eq!(
            summary(&stats),
            RescanSummary {
                scanned: 7,
                added: 1,
                updated: 1
            }
        );
    }
}
