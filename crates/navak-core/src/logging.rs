//! File logging with daily rotation.
//!
//! Records go through a background writer thread, so logging never blocks the
//! caller. The returned [`LogGuard`] must stay alive for as long as logging is
//! needed: dropping it flushes whatever is still queued.

use std::path::Path;

use tracing::Subscriber;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::{LevelFilter, filter_fn};
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::{Error, Result};

/// How many daily files are kept before the oldest is removed.
const KEPT_FILES: usize = 14;

/// Keeps the background log writer alive. Dropping it flushes pending records.
#[must_use = "dropping the guard stops log delivery"]
pub struct LogGuard {
    _worker: WorkerGuard,
}

/// Builds a subscriber that writes to `<logs_dir>/<name>.<date>.log`.
///
/// `level` is one of `error`, `warn`, `info`, `debug` or `trace`, in any letter case.
///
/// # Errors
/// Fails when the directory cannot be created or the level is not a known name.
pub fn file_subscriber(
    logs_dir: &Path,
    name: &str,
    level: &str,
) -> Result<(impl Subscriber + Send + Sync + 'static, LogGuard)> {
    let level: tracing::Level = level
        .trim()
        .parse()
        .map_err(|_| Error::Logging(format!("unknown log level {level:?}")))?;
    // Connectors log the destination even when DNS fails. Filter these targets
    // on every worker that uses the subscriber, including spawned client tasks.
    let filter = filter_fn(move |metadata| {
        *metadata.level() <= level
            && !matches!(
                metadata.target(),
                "reqwest::connect" | "hyper_util::client::legacy::connect::http"
            )
    })
    .with_max_level_hint(LevelFilter::from_level(level));
    std::fs::create_dir_all(logs_dir).map_err(|e| Error::io("create", logs_dir, e))?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(name)
        .filename_suffix("log")
        .max_log_files(KEPT_FILES)
        .build(logs_dir)
        .map_err(|e| Error::Logging(e.to_string()))?;
    let (writer, worker) = tracing_appender::non_blocking(appender);
    let layer = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_ansi(false)
        .with_target(true)
        .with_span_events(FmtSpan::NONE);
    let subscriber = tracing_subscriber::registry().with(filter).with(layer);
    Ok((subscriber, LogGuard { _worker: worker }))
}

/// Installs file logging as the global default for the whole process.
///
/// # Errors
/// Fails when the subscriber cannot be built or another one is already installed.
pub fn init(logs_dir: &Path, name: &str, level: &str) -> Result<LogGuard> {
    let (subscriber, guard) = file_subscriber(logs_dir, name, level)?;
    subscriber
        .try_init()
        .map_err(|e| Error::Logging(e.to_string()))?;
    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logged_text(level: &str, emit: impl FnOnce()) -> String {
        let dir = tempfile::tempdir().unwrap();
        let (subscriber, guard) = file_subscriber(dir.path(), "test", level).unwrap();
        tracing::subscriber::with_default(subscriber, emit);
        drop(guard);
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect()
    }

    #[test]
    fn file_subscriber_should_write_records_to_a_file() {
        let text = logged_text("info", || {
            tracing::info!(marker = "navak-log-probe", "hello")
        });

        assert!(
            text.contains("navak-log-probe"),
            "log file content: {text:?}"
        );
    }

    #[test]
    fn file_subscriber_should_drop_records_below_the_level() {
        let text = logged_text("warn", || tracing::info!("quiet-probe"));

        assert!(!text.contains("quiet-probe"));
    }

    #[test]
    fn file_subscriber_omits_connector_destinations_and_keeps_the_requested_level_elsewhere() {
        for level in ["debug", "trace"] {
            let text = logged_text(level, || {
                tracing::debug!(target: "reqwest::connect", "fixture-hostname");
                tracing::debug!(target: "hyper_util::client::legacy::connect::http", "fixture-peer");
                tracing::debug!(target: "hyper_util::client::legacy::pool", "sibling-debug");
                tracing::trace!(target: "reqwest::connect::other", "separate-target-trace");
            });
            assert!(!text.contains("fixture-hostname"));
            assert!(!text.contains("fixture-peer"));
            assert!(text.contains("sibling-debug"));
            assert_eq!(text.contains("separate-target-trace"), level == "trace");
        }
    }

    #[test]
    fn file_subscriber_should_reject_an_invalid_level() {
        let dir = tempfile::tempdir().unwrap();

        let result = file_subscriber(dir.path(), "test", "not a level!!");

        assert!(matches!(result.err(), Some(Error::Logging(_))));
    }
}
