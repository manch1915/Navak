//! The call log: one [`CallRecord`] per scheduled request, in memory and on disk.
//!
//! Records carry no arguments and no results. The free texts they do carry (tool name, client
//! id, error) pass through the [`LogRedactor`] before they are kept anywhere, so a token that
//! ends up in one of them is masked in the ring, on disk and in the `tracing` line alike. The newest records stay in a bounded ring for
//! [`Gateway::calls`](crate::Gateway::calls). A bounded queue feeds `calls.ndjson` in the log
//! directory, rotated to `calls.1.ndjson` at the size limit. When the disk falls behind, the
//! latest records can be skipped on disk while still entering the ring.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use navak_core::mcp::{CallOutcome, CallRecord, ServerName};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::redact::LogRedactor;

/// Records kept in memory.
pub(crate) const RING_CAPACITY: usize = 1000;
const DISK_CAPACITY: usize = RING_CAPACITY;
const MAX_FIELD_BYTES: usize = 1024;
/// Default size at which the log file is rotated.
pub const DEFAULT_MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const FILE_NAME: &str = "calls.ndjson";
const OLD_FILE_NAME: &str = "calls.1.ndjson";

/// Which records [`Gateway::calls`](crate::Gateway::calls) returns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallFilter {
    /// Only calls to this server.
    pub server: Option<ServerName>,
    /// Only calls from this client id.
    pub client: Option<String>,
    /// Only calls that did not end [`CallOutcome::Ok`].
    pub failures_only: bool,
}

impl CallFilter {
    fn matches(&self, record: &CallRecord) -> bool {
        self.server
            .as_ref()
            .is_none_or(|server| *server == record.server)
            && self
                .client
                .as_ref()
                .is_none_or(|client| record.client.as_ref() == Some(client))
            && (!self.failures_only || record.outcome != CallOutcome::Ok)
    }
}

pub(crate) struct CallLog {
    ring: Mutex<VecDeque<CallRecord>>,
    dir: Option<PathBuf>,
    max_bytes: u64,
    writer: Mutex<Writer>,
    redactor: Arc<LogRedactor>,
}

enum Writer {
    Idle,
    Running {
        sender: mpsc::Sender<CallRecord>,
        task: JoinHandle<()>,
    },
    Closed,
}

impl CallLog {
    pub(crate) fn new(dir: Option<PathBuf>, max_bytes: u64, redactor: Arc<LogRedactor>) -> Self {
        Self {
            ring: Mutex::new(VecDeque::new()),
            dir,
            max_bytes,
            writer: Mutex::new(Writer::Idle),
            redactor,
        }
    }

    pub(crate) fn record(&self, mut record: CallRecord) {
        for text in [&mut record.name, &mut record.client, &mut record.error]
            .into_iter()
            .flatten()
        {
            // Masked before it is cut, so a cut can never leave half a secret behind.
            *text = self.redactor.redact_owned(std::mem::take(text));
            if text.capacity() > MAX_FIELD_BYTES {
                let mut end = text.len().min(MAX_FIELD_BYTES);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                *text = text[..end].to_owned();
            }
        }
        tracing::debug!(
            server = %record.server,
            outcome = ?record.outcome,
            queue_ms = record.queue_ms,
            duration_ms = record.duration_ms,
            "call {}",
            record.name.as_deref().unwrap_or("-")
        );
        {
            let mut ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
            if ring.len() == RING_CAPACITY {
                ring.pop_front();
            }
            ring.push_back(record.clone());
        }
        let Some(dir) = &self.dir else { return };
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*writer, Writer::Idle) {
            let (sender, rx) = mpsc::channel(DISK_CAPACITY);
            let task = tokio::spawn(write_records(dir.clone(), self.max_bytes, rx));
            *writer = Writer::Running { sender, task };
        }
        if let Writer::Running { sender, .. } = &*writer {
            let _ = sender.try_send(record);
        }
    }

    /// Close the queue and let the writer flush what it can before the gateway deadline.
    pub(crate) async fn shutdown(&self, deadline: tokio::time::Instant) {
        let writer = std::mem::replace(
            &mut *self.writer.lock().unwrap_or_else(PoisonError::into_inner),
            Writer::Closed,
        );
        if let Writer::Running { sender, mut task } = writer {
            drop(sender);
            if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
                task.abort();
            }
        }
    }

    /// The newest matching records, newest first.
    pub(crate) fn recent(&self, filter: &CallFilter, limit: usize) -> Vec<CallRecord> {
        let ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        ring.iter()
            .rev()
            .filter(|record| filter.matches(record))
            .take(limit)
            .cloned()
            .collect()
    }
}

async fn write_records(dir: PathBuf, max_bytes: u64, mut rx: mpsc::Receiver<CallRecord>) {
    if let Err(err) = tokio::fs::create_dir_all(&dir).await {
        tracing::warn!("call log disabled, cannot create {}: {err}", dir.display());
        return;
    }
    let path = dir.join(FILE_NAME);
    let mut file = None;
    let mut size = tokio::fs::metadata(&path)
        .await
        .map_or(0, |meta| meta.len());
    while let Some(record) = rx.recv().await {
        let Ok(mut line) = serde_json::to_vec(&record) else {
            continue;
        };
        line.push(b'\n');
        if size > 0 && size + line.len() as u64 > max_bytes {
            file = None;
            if let Err(err) = tokio::fs::rename(&path, dir.join(OLD_FILE_NAME)).await {
                tracing::warn!("could not rotate the call log: {err}");
            }
            size = 0;
        }
        if file.is_none() {
            match tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .await
            {
                Ok(opened) => file = Some(opened),
                Err(err) => {
                    tracing::warn!("cannot open the call log: {err}");
                    continue;
                }
            }
        }
        if let Some(open) = file.as_mut() {
            match open.write_all(&line).await {
                Ok(()) => size += line.len() as u64,
                Err(err) => {
                    tracing::warn!("cannot write the call log: {err}");
                    file = None;
                }
            }
        }
    }
    if let Some(mut file) = file
        && let Err(err) = file.flush().await
    {
        tracing::warn!("cannot flush the call log: {err}");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use navak_core::mcp::CallKind;

    use super::*;

    fn redactor() -> Arc<LogRedactor> {
        Arc::new(LogRedactor::new(navak_redact::SharedKnown::new()))
    }

    fn record(server: &str, outcome: CallOutcome, n: i64) -> CallRecord {
        CallRecord {
            at: n,
            server: ServerName::new(server).unwrap(),
            kind: CallKind::Tool,
            name: Some("echo".into()),
            client: Some("c1".into()),
            queue_ms: 0,
            duration_ms: 1,
            outcome,
            error: None,
        }
    }

    #[test]
    fn recent_should_filter_and_return_newest_first() {
        let log = CallLog::new(None, DEFAULT_MAX_LOG_BYTES, redactor());
        log.record(record("a", CallOutcome::Ok, 1));
        log.record(record("b", CallOutcome::Timeout, 2));
        log.record(record("a", CallOutcome::Rejected, 3));
        let all = log.recent(&CallFilter::default(), 10);
        assert_eq!(all.iter().map(|r| r.at).collect::<Vec<_>>(), [3, 2, 1]);
        let filter = CallFilter {
            server: Some(ServerName::new("a").unwrap()),
            failures_only: true,
            ..CallFilter::default()
        };
        assert_eq!(log.recent(&filter, 10).len(), 1);
        assert_eq!(log.recent(&CallFilter::default(), 2).len(), 2);
    }

    #[test]
    fn free_texts_should_be_masked_before_they_are_kept() {
        let log = CallLog::new(None, DEFAULT_MAX_LOG_BYTES, redactor());
        let token = ["ghp", "_", "Zq8wXv3Lm9TrKp2Yb7Nc4Hd6Fs1Jg5Ue0WaQx"].concat();
        let mut entry = record("a", CallOutcome::UpstreamFailure, 1);
        entry.name = Some(format!("Authorization: Bearer {token}"));
        // A long text with the secret just before the field limit: masked, never cut in half.
        entry.error = Some(format!("{} {token} {}", "x".repeat(1000), "y".repeat(5000)));
        log.record(entry);
        let kept = format!("{:?}", log.recent(&CallFilter::default(), 1));
        assert!(!kept.contains(&token[..10]), "{kept}");
        assert!(kept.contains("‹secret: "), "{kept}");
    }

    #[test]
    fn values_known_to_the_engine_should_be_masked_in_every_form_even_when_added_late() {
        // Fake and plain: no rule would ever take it for a key.
        let early = "plain-engine-value-one";
        let late = "plain-engine-value-two";
        let known =
            navak_redact::SharedKnown::from_known(navak_redact::KnownSecrets::from_values([early]));
        let log = CallLog::new(
            None,
            DEFAULT_MAX_LOG_BYTES,
            Arc::new(LogRedactor::new(known.clone())),
        );
        // Base64 of "user:<early>", as in `Authorization: Basic`.
        let basic = "dXNlcjpwbGFpbi1lbmdpbmUtdmFsdWUtb25l";
        let mut first = record("a", CallOutcome::UpstreamFailure, 1);
        first.name = Some(format!("x {early} y"));
        first.error = Some(format!("Authorization: Basic {basic}"));
        log.record(first);
        known.add([late]);
        let mut second = record("a", CallOutcome::UpstreamFailure, 2);
        second.error = Some(format!(r#"{{"note":"{late}"}}"#));
        log.record(second);

        let kept = format!("{:?}", log.recent(&CallFilter::default(), 2));
        for leaked in ["plain-engine", "bGFpbi1lbmdpbmUtdmFsdWUtb25l"] {
            assert!(!kept.contains(leaked), "{kept}");
        }
        assert_eq!(kept.matches("known-secret").count(), 3, "{kept}");
    }

    #[test]
    fn ring_should_keep_only_the_newest_records() {
        let log = CallLog::new(None, DEFAULT_MAX_LOG_BYTES, redactor());
        for n in 0..(RING_CAPACITY as i64 + 5) {
            log.record(record("a", CallOutcome::Ok, n));
        }
        let all = log.recent(&CallFilter::default(), usize::MAX);
        assert_eq!(all.len(), RING_CAPACITY);
        assert_eq!(all.last().map(|r| r.at), Some(5));
    }

    #[tokio::test]
    async fn a_stalled_disk_writer_keeps_a_bounded_backlog_without_losing_ring_entries() {
        let dir = tempfile::tempdir().unwrap();
        let log = CallLog::new(
            Some(dir.path().to_path_buf()),
            DEFAULT_MAX_LOG_BYTES,
            redactor(),
        );
        // Holding the receiver without polling simulates a writer stuck on disk I/O.
        let (sender, mut rx) = mpsc::channel(DISK_CAPACITY);
        let task = tokio::spawn(std::future::pending());
        *log.writer.lock().unwrap() = Writer::Running { sender, task };
        let mut large = record("a", CallOutcome::Ok, 0);
        large.name = Some("€".repeat(MAX_FIELD_BYTES));
        log.record(large);
        for n in 1..RING_CAPACITY + 5 {
            log.record(record("a", CallOutcome::Ok, n as i64));
        }

        assert_eq!(
            rx.len(),
            RING_CAPACITY,
            "the backlog grew beyond the disk queue budget"
        );
        let first = rx.try_recv().unwrap();
        assert_eq!(first.at, 0);
        assert_eq!(first.name.unwrap().len(), MAX_FIELD_BYTES - 1);
        assert_eq!(
            log.recent(&CallFilter::default(), 1)[0].at,
            (RING_CAPACITY + 4) as i64
        );
        log.shutdown(tokio::time::Instant::now()).await;
    }

    #[tokio::test]
    async fn file_should_rotate_when_it_grows_past_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let log = CallLog::new(Some(dir.path().to_path_buf()), 600, redactor());
        for n in 0..10 {
            log.record(record("a", CallOutcome::Ok, n));
        }
        let current = dir.path().join(FILE_NAME);
        let old = dir.path().join(OLD_FILE_NAME);
        for _ in 0..100 {
            if std::fs::read_to_string(&current).is_ok_and(|text| text.contains("\"at\":9")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let text = std::fs::read_to_string(&current).unwrap();
        assert!(text.len() <= 600, "{}", text.len());
        assert!(old.is_file());
        for line in text.lines() {
            let parsed: CallRecord = serde_json::from_str(line).unwrap();
            assert_eq!(parsed.server.as_str(), "a");
        }
    }
}
