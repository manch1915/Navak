//! The thread that does the network, disk and engine work of updates.
//!
//! It is started only when updates are on. The window sends [`Job`]s without blocking
//! ([`Service::send`]) and receives [`Event`]s on a tokio channel, which GPUI's
//! foreground executor can await. One job runs at a time, in order.

use std::path::PathBuf;
use std::time::SystemTime;

use navak_update::{
    DownloadError, DownloadLimits, Downloader, ManifestError, TrustedKeys, UpdatePolicy,
};
use tokio::sync::{mpsc, watch};

use super::apply::{ApplyJob, Launched, RollbackJob};
use super::census::Census;
use super::{CHANNEL, Checked, Failure, Progress, Version};

/// Jobs waiting for the thread. The window sends one at a time.
const JOBS: usize = 8;
/// Events waiting for the window.
const EVENTS: usize = 64;

/// What the service needs; tests point it at a local server and a test key.
#[derive(Clone, Debug)]
pub struct ServiceConfig {
    /// Address of `latest.json`.
    pub manifest_url: String,
    /// The keys the manifest must be signed with.
    pub keys: TrustedKeys,
    /// The running version.
    pub current: Version,
    /// Where packages go.
    pub updates_dir: PathBuf,
    /// Download limits; `require_https` also covers the manifest.
    pub limits: DownloadLimits,
    /// The engine's pipe, for the census.
    pub pipe_name: String,
}

/// Work for the thread.
#[derive(Debug)]
pub enum Job {
    /// Read the manifest and, when a newer version is offered, download its package.
    Check,
    /// Ask the engine what an update would interrupt.
    Census,
    /// Check the package again and start `Update.exe`.
    Apply(Box<ApplyJob>),
    /// Start `Update.exe` with an older package.
    Rollback(Box<RollbackJob>),
}

/// What the thread tells the window.
#[derive(Debug)]
pub enum Event {
    /// A package is being fetched.
    Progress {
        /// Its version.
        version: Version,
        /// How far.
        progress: Progress,
    },
    /// A check ended.
    Checked(Result<Checked, Failure>),
    /// The engine's numbers; `None` when it did not answer.
    Census(Option<Census>),
    /// `Update.exe` runs (keep the value until exit) or did not start.
    Applied(Result<Launched, Failure>),
    /// The same for a rollback.
    RolledBack(Result<Launched, Failure>),
}

/// Handle to the service thread; dropping it ends the thread after the current job.
#[derive(Debug)]
pub struct Service {
    jobs: mpsc::Sender<Job>,
}

impl Service {
    /// Starts the thread.
    ///
    /// # Errors
    /// When the thread or its runtime cannot be created.
    pub fn spawn(config: ServiceConfig) -> std::io::Result<(Self, mpsc::Receiver<Event>)> {
        let (jobs_tx, jobs_rx) = mpsc::channel(JOBS);
        let (events_tx, events_rx) = mpsc::channel(EVENTS);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        std::thread::Builder::new()
            .name("navak-update".to_owned())
            .spawn(move || runtime.block_on(run(config, jobs_rx, events_tx)))?;
        Ok((Self { jobs: jobs_tx }, events_rx))
    }

    /// Queues a job without blocking.
    ///
    /// # Errors
    /// [`Failure::Stopped`] when the thread is gone or not keeping up.
    pub fn send(&self, job: Job) -> Result<(), Failure> {
        self.jobs.try_send(job).map_err(|_| Failure::Stopped)
    }
}

async fn run(config: ServiceConfig, mut jobs: mpsc::Receiver<Job>, events: mpsc::Sender<Event>) {
    while let Some(job) = jobs.recv().await {
        let event = match job {
            Job::Check => Event::Checked(check(&config, &events).await),
            Job::Census => Event::Census(super::census::ask(&config.pipe_name).await),
            Job::Apply(job) => Event::Applied(super::apply::launch(&job)),
            Job::Rollback(job) => Event::RolledBack(super::apply::launch_rollback(&job)),
        };
        if events.send(event).await.is_err() {
            break;
        }
    }
}

/// One check: the manifest, its rules, the package.
pub async fn check(
    config: &ServiceConfig,
    events: &mpsc::Sender<Event>,
) -> Result<Checked, Failure> {
    let downloader = Downloader::new(config.updates_dir.clone(), config.limits.clone())
        .map_err(|error| download_failure(&error))?;
    let (manifest, signature) = downloader
        .fetch_manifest(&config.manifest_url)
        .await
        .map_err(|error| download_failure(&error))?;
    let policy = UpdatePolicy {
        current: config.current.clone(),
        channel: CHANNEL.to_owned(),
        now: SystemTime::now(),
    };
    let verified = match navak_update::verify_manifest(&manifest, &signature, &config.keys, &policy)
    {
        Ok(verified) => verified,
        Err(ManifestError::NotNewer { .. }) => return Ok(Checked::UpToDate),
        Err(error) => {
            tracing::warn!(%error, "update manifest refused");
            return Err(manifest_failure(&error));
        }
    };
    let version = verified.version().clone();
    let (progress_tx, mut progress_rx) = watch::channel(Progress {
        downloaded: 0,
        total: verified.package().size,
    });
    let download = downloader.prepare(&verified, &progress_tx);
    tokio::pin!(download);
    let mut shown_percent = None;
    let outcome = loop {
        tokio::select! {
            outcome = &mut download => break outcome,
            Ok(()) = progress_rx.changed() => {
                let progress = *progress_rx.borrow_and_update();
                let percent = percent(progress);
                if shown_percent != Some(percent) {
                    shown_percent = Some(percent);
                    let _ = events
                        .send(Event::Progress { version: version.clone(), progress })
                        .await;
                }
            }
        }
    };
    match outcome {
        Ok(prepared) => Ok(Checked::Ready(prepared)),
        Err(error) => {
            tracing::warn!(%error, "update download failed");
            Err(download_failure(&error))
        }
    }
}

/// Whole percent of a download, for the status bar.
pub fn percent(progress: Progress) -> u8 {
    if progress.total == 0 {
        return 0;
    }
    let share = progress.downloaded.min(progress.total).saturating_mul(100) / progress.total;
    u8::try_from(share).unwrap_or(100)
}

fn download_failure(error: &DownloadError) -> Failure {
    match error {
        DownloadError::Url(_) => Failure::Address,
        DownloadError::Network(_) | DownloadError::Incomplete { .. } | DownloadError::Client(_) => {
            Failure::Network
        }
        DownloadError::Status(code) => Failure::Server(*code),
        DownloadError::TooLarge { .. }
        | DownloadError::SizeExceeded { .. }
        | DownloadError::ManifestTooLarge => Failure::TooLarge,
        DownloadError::SignatureTooLarge => Failure::SignatureFormat,
        DownloadError::HashMismatch { .. } | DownloadError::RangeMismatch => Failure::Damaged,
        DownloadError::Name(_) => Failure::Manifest,
        DownloadError::Location(_) | DownloadError::Io(_) => Failure::Disk,
    }
}

fn manifest_failure(error: &ManifestError) -> Failure {
    match error {
        ManifestError::UntrustedKey | ManifestError::BadSignature | ManifestError::Key(_) => {
            Failure::Signature
        }
        ManifestError::SignatureFormat(_) => Failure::SignatureFormat,
        ManifestError::Expired(_) | ManifestError::Date(_) => Failure::Expired,
        ManifestError::TooLarge => Failure::TooLarge,
        _ => Failure::Manifest,
    }
}
