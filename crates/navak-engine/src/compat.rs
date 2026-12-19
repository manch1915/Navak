//! The compatibility check after an update of the agent CLI (`compat.*`).
//!
//! Claude Code updates itself, and a new version may change the stream Navak reads. The
//! engine reads the CLI's version at start and every few hours; when it differs from the
//! version it saw before, the owner's check command (`[schedule] compat_command`, for the
//! owner's own build `just live`) runs in its folder, and the result is announced
//! (`compat.checked`, plus an `engine.notice` when it failed). Without a command the
//! version is only noted. The first version the engine ever sees is noted without a check:
//! there is nothing it was updated from.
//!
//! What the engine saw and the last run are kept in `compat.json` in its data folder.
//! Logs carry versions and exit codes only, never the output.

use std::ffi::OsStr;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use navak_ipc::{CompatRun, CompatStatus, Event, NoticeLevel, RpcError};
use serde::{Deserialize, Serialize};

/// How often the version is read again.
const RECHECK: Duration = Duration::from_secs(6 * 60 * 60);

/// How long after the engine starts the first look comes: not in the way of the start.
const FIRST_LOOK: Duration = Duration::from_secs(60);

/// The longest a check may run.
const CHECK_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Bytes of output kept.
const TAIL_BYTES: usize = 4 * 1024;

/// Reading the CLI's version.
pub(crate) type VersionFuture = Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// Reads the CLI's version; `None` when it could not.
pub(crate) type VersionReader = Arc<dyn Fn() -> VersionFuture + Send + Sync>;

/// Sends an event to the clients.
pub(crate) type Publish = Arc<dyn Fn(Event) + Send + Sync>;

/// What `compat.json` holds.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Kept {
    /// The CLI version last seen.
    seen: Option<String>,
    /// The last run of the check.
    last: Option<CompatRun>,
}

struct Inner {
    version: VersionReader,
    command: Option<Vec<String>>,
    dir: PathBuf,
    file: PathBuf,
    publish: Publish,
    kept: Mutex<Kept>,
    /// One check at a time.
    running: tokio::sync::Mutex<()>,
}

/// The compatibility check; cheap to clone.
#[derive(Clone)]
pub(crate) struct Compat {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Compat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compat")
            .field("configured", &self.inner.command.is_some())
            .finish_non_exhaustive()
    }
}

impl Compat {
    /// A check of `command` in `dir`, keeping its state in `data_dir/compat.json`.
    pub(crate) fn new(
        version: VersionReader,
        command: Option<Vec<String>>,
        dir: PathBuf,
        data_dir: &std::path::Path,
        publish: Publish,
    ) -> Self {
        let file = data_dir.join("compat.json");
        let kept = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            inner: Arc::new(Inner {
                version,
                command: command.filter(|argv| !argv.is_empty()),
                dir,
                file,
                publish,
                kept: Mutex::new(kept),
                running: tokio::sync::Mutex::new(()),
            }),
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.inner
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self) {
        let bytes = match serde_json::to_vec_pretty(&*self.kept()) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!(%err, "compat: the state could not be written");
                return;
            }
        };
        if let Err(err) = std::fs::write(&self.inner.file, bytes) {
            tracing::warn!(kind = ?err.kind(), "compat: the state could not be written");
        }
    }

    /// `compat.status`.
    pub(crate) async fn status(&self) -> CompatStatus {
        let cli_version = (self.inner.version)().await;
        self.status_with(cli_version)
    }

    fn status_with(&self, cli_version: Option<String>) -> CompatStatus {
        CompatStatus {
            configured: self.inner.command.is_some(),
            cli_version,
            last: self.kept().last.clone(),
            running: self.inner.running.try_lock().is_err(),
        }
    }

    /// `compat.check`: runs the check now, whatever the version.
    pub(crate) async fn check_now(&self) -> Result<CompatStatus, RpcError> {
        if self.inner.command.is_none() {
            return Err(RpcError::bad_request(
                "no check command is set: [schedule] compat_command in config.toml",
            ));
        }
        let version = (self.inner.version)().await;
        self.run(version.unwrap_or_default()).await;
        Ok(self.status_with(self.kept().seen.clone()))
    }

    /// Reads the version and runs the check when it changed. Returns whether it ran.
    pub(crate) async fn look(&self) -> bool {
        let Some(version) = (self.inner.version)().await else {
            return false;
        };
        let before = {
            let mut kept = self.kept();
            let before = kept.seen.replace(version.clone());
            if before.as_deref() == Some(version.as_str()) {
                return false;
            }
            before
        };
        self.save();
        let Some(before) = before else {
            tracing::info!(version = %version, "compat: first CLI version noted");
            return false;
        };
        tracing::info!(from = %before, to = %version, "compat: the agent CLI was updated");
        if self.inner.command.is_none() {
            return false;
        }
        self.run(version).await;
        true
    }

    /// Looks right after the start and then every [`RECHECK`] until the task is dropped.
    pub(crate) async fn run_forever(self) {
        tokio::time::sleep(FIRST_LOOK).await;
        loop {
            self.look().await;
            tokio::time::sleep(RECHECK).await;
        }
    }

    async fn run(&self, cli_version: String) {
        let Some(argv) = self.inner.command.clone() else {
            return;
        };
        let _one = self.inner.running.lock().await;
        let started_at = now_ms();
        let started = Instant::now();
        let program = PathBuf::from(&argv[0]);
        let args: Vec<&OsStr> = argv[1..].iter().map(OsStr::new).collect();
        let ran =
            crate::gh::run_program(&program, &args, &self.inner.dir, &[], CHECK_TIMEOUT).await;
        let (exit_code, output_tail) = match ran {
            Ok(ran) => {
                let mut all = ran.stdout;
                all.extend_from_slice(&ran.stderr);
                (ran.code, tail(&all))
            }
            Err(err) => (None, format!("the check could not start: {}", err.kind())),
        };
        let run = CompatRun {
            cli_version: cli_version.clone(),
            passed: exit_code == Some(0),
            exit_code,
            started_at,
            took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            output_tail,
        };
        tracing::info!(version = %cli_version, code = ?exit_code, passed = run.passed, "compat: check ended");
        let passed = run.passed;
        self.kept().last = Some(run);
        self.save();
        let status = self.status_with(Some(cli_version.clone()));
        (self.inner.publish)(Event::CompatChecked(Box::new(status)));
        if !passed {
            (self.inner.publish)(Event::EngineNotice {
                missed_session_events: false,
                level: NoticeLevel::Warning,
                message: format!(
                    "The compatibility check failed after the agent CLI was updated to {cli_version}."
                ),
            });
        }
    }
}

/// The last [`TAIL_BYTES`] of `bytes`, as text.
fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut start = text.len().saturating_sub(TAIL_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

fn now_ms() -> navak_core::model::Timestamp {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Reads `<claude> --version`: the first word of its output.
pub(crate) fn claude_version(cli: Arc<crate::agent_cli::AgentCli>) -> VersionReader {
    Arc::new(move || {
        let cli = Arc::clone(&cli);
        Box::pin(async move {
            let exe = cli.executable().ok()?;
            let dir = exe.parent()?.to_path_buf();
            let ran = crate::gh::run_program(
                &exe,
                &[OsStr::new("--version")],
                &dir,
                &[],
                Duration::from_secs(30),
            )
            .await
            .ok()?;
            if ran.code != Some(0) {
                return None;
            }
            String::from_utf8_lossy(&ran.stdout)
                .split_whitespace()
                .next()
                .map(str::to_owned)
        }) as VersionFuture
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_update_of_the_cli_should_run_the_check_once_and_announce_it() {
        let dir = tempfile::tempdir().unwrap();
        let check = dir.path().join("check.cmd");
        std::fs::write(
            &check,
            "@echo off\r\necho live tests failed\r\nexit /b 3\r\n",
        )
        .unwrap();
        let version = Arc::new(Mutex::new("2.1.1".to_owned()));
        let read = Arc::clone(&version);
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let compat = Compat::new(
            Arc::new(move || {
                let v = read.lock().unwrap().clone();
                Box::pin(async move { Some(v) }) as VersionFuture
            }),
            Some(vec![check.display().to_string()]),
            dir.path().to_path_buf(),
            dir.path(),
            Arc::new(move |event: Event| sink.lock().unwrap().push(event.name().to_owned())),
        );

        let first = compat.look().await;
        let same = compat.look().await;
        *version.lock().unwrap() = "2.1.2".to_owned();
        let updated = compat.look().await;
        let again = compat.look().await;
        let status = compat.status().await;

        assert_eq!((first, same, updated, again), (false, false, true, false));
        let last = status.last.unwrap();
        assert_eq!(
            (last.cli_version.as_str(), last.passed, last.exit_code),
            ("2.1.2", false, Some(3))
        );
        assert!(last.output_tail.contains("live tests failed"));
        assert_eq!(*events.lock().unwrap(), ["compat.checked", "engine.notice"]);
        // Kept across engines.
        let kept: Kept =
            serde_json::from_slice(&std::fs::read(dir.path().join("compat.json")).unwrap())
                .unwrap();
        assert_eq!(kept.seen.as_deref(), Some("2.1.2"));
    }
}
