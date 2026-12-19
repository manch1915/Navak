//! Local installation of signed packages. The archive and its permission record are
//! one SQLite row. Neither listing nor installing a package constructs a guest instance.
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use navak_files::{RelPath, Root};
use navak_ipc::{ErrorCode, PluginInfo, PluginRequest, PluginResult, RpcError};
use navak_plugins::{
    PackageLimits, PluginRecord, TrustedPublisher, TrustedPublishers, VerifiedPackage,
};
use navak_store::{Store, plugins::StoredPlugin};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::sync::Semaphore;

mod panel;
#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(crate) struct Plugins {
    store: Store,
    config: PathBuf,
    // Bound simultaneous pinned reads, signature checks and signed archives in memory.
    worker: Arc<Semaphore>,
    panels: Arc<Semaphore>,
    masking: crate::secrets::Masking,
    feed: Option<Arc<crate::devices::reads::Source>>,
    sender: Option<navak_sessions::SessionManager>,
    publications: Option<crate::artifacts::publication::Publications>,
}

impl std::fmt::Debug for Plugins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugins").finish_non_exhaustive()
    }
}

struct Reviewed {
    bytes: Vec<u8>,
    package: VerifiedPackage,
    digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustFile {
    publishers: Vec<TrustedPublisher>,
}

fn unavailable() -> RpcError {
    RpcError::new(ErrorCode::Unavailable, "plugin library unavailable")
}

fn stale() -> RpcError {
    RpcError::conflict("the plugin changed; inspect its current version")
}

fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>, RpcError> {
    let rejected = || RpcError::bad_request("choose a regular local file within the size limit");
    let root = path.parent().ok_or_else(rejected)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(rejected)?;
    let relative = RelPath::parse(name).map_err(|_| rejected())?;
    let mut file = Root::pin_local_file(root, &relative).map_err(|_| rejected())?;
    file.check_plain().map_err(|_| rejected())?;
    if file.file().metadata().map_err(|_| rejected())?.len() > limit {
        return Err(rejected());
    }
    let mut bytes = Vec::new();
    file.file()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| rejected())?;
    file.check_plain().map_err(|_| rejected())?;
    if bytes.len() as u64 > limit {
        return Err(rejected());
    }
    Ok(bytes)
}

fn trust_file(config: &Path) -> Result<TrustedPublishers, RpcError> {
    let trust_error = || RpcError::bad_request("configure trusted public keys in plugins.toml");
    let file = read_file(&config.join("plugins.toml"), 128 * 1024).map_err(|_| trust_error())?;
    parse_trust(&file)
}

fn parse_trust(bytes: &[u8]) -> Result<TrustedPublishers, RpcError> {
    let trust_error = || RpcError::bad_request("configure trusted public keys in plugins.toml");
    let text = std::str::from_utf8(bytes).map_err(|_| trust_error())?;
    let trust: TrustFile = toml::from_str(text).map_err(|_| trust_error())?;
    TrustedPublishers::from_entries(&trust.publishers).map_err(|_| trust_error())
}

fn verify(config: &Path, bytes: Vec<u8>) -> Result<Reviewed, RpcError> {
    let publishers = trust_file(config)?;
    let package = navak_plugins::verify_package(&bytes, &publishers, &PackageLimits::default())
        .map_err(|_| RpcError::bad_request("plugin signature or package is invalid"))?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    Ok(Reviewed {
        bytes,
        package,
        digest,
    })
}

fn record(row: &StoredPlugin) -> Result<PluginRecord, RpcError> {
    serde_json::from_str(&row.record).map_err(|_| unavailable())
}

fn receipt(digest: &str, revision: Option<&str>) -> String {
    let mut hash = Sha256::new();
    hash.update(b"skiff-plugin-review-v1\0");
    hash.update(digest.as_bytes());
    hash.update([0]);
    hash.update(revision.unwrap_or_default().as_bytes());
    format!("{:x}", hash.finalize())
}

fn view(
    record: &PluginRecord,
    digest: String,
    revision: Option<&str>,
    installed: bool,
    trusted: bool,
) -> PluginInfo {
    let rights = &record.requested;
    let operations = [
        (rights.storage, "storage"),
        (rights.read_session, "read-session"),
        (rights.send_to_session, "send-to-session"),
        (rights.outbox_propose, "outbox-propose"),
    ]
    .into_iter()
    .filter(|(enabled, _)| *enabled)
    .map(|(_, name)| name.to_owned())
    .collect();
    PluginInfo {
        id: record.id.clone(),
        name: record.name.clone(),
        version: record.version.to_string(),
        publisher: record.publisher.to_string(),
        review: receipt(&digest, revision),
        digest,
        operations,
        http_hosts: rights.http_hosts.clone(),
        installed,
        trusted,
        enabled: installed && trusted && record.enabled,
        enabled_after_install: None,
        panels: Vec::new(),
    }
}

impl Plugins {
    pub(crate) fn new(store: Store, config_dir: &Path, masking: crate::secrets::Masking) -> Self {
        Self {
            store,
            config: config_dir.into(),
            feed: None,
            sender: None,
            publications: None,
            panels: Arc::new(Semaphore::new(1)),
            masking,
            worker: Arc::new(Semaphore::new(1)),
        }
    }

    pub(crate) fn with_session_feed(mut self, source: Arc<crate::devices::reads::Source>) -> Self {
        self.feed = Some(source);
        self
    }

    pub(crate) fn with_session_sender(mut self, sender: navak_sessions::SessionManager) -> Self {
        self.sender = Some(sender);
        self
    }

    pub(crate) fn with_publications(
        mut self,
        publications: crate::artifacts::publication::Publications,
    ) -> Self {
        self.publications = Some(publications);
        self
    }

    async fn existing(&self, id: String) -> Result<Option<StoredPlugin>, RpcError> {
        self.store
            .call(move |db| db.plugin_record(&id))
            .await
            .map_err(|_| unavailable())
    }

    /// Called on the plugin worker for the installation revision selected for launch.
    pub(crate) fn installed_storage(
        &self,
        id: &str,
        revision: &str,
        active: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<navak_plugins::storage::InstalledStorage, navak_plugins::storage::StorageError>
    {
        let config = self.config.clone();
        navak_plugins::storage::InstalledStorage::open_while_active(
            self.store.clone(),
            id,
            revision,
            move || trust_file(&config).unwrap_or_default(),
            active,
        )
    }

    /// A removed, unreadable or malformed trust file makes every grant ineffective.
    async fn current_trust(&self) -> Result<TrustedPublishers, RpcError> {
        let config = self.config.clone();
        tokio::task::spawn_blocking(move || trust_file(&config).unwrap_or_default())
            .await
            .map_err(|_| unavailable())
    }

    pub(crate) async fn apply_connected(
        &self,
        request: PluginRequest,
        owner: navak_ipc::ConnectionContext,
    ) -> Result<PluginResult, RpcError> {
        let (id, review, operation, session) = match request {
            PluginRequest::InSession {
                id,
                review,
                session,
                operation,
            } => {
                let op = match operation {
                    navak_ipc::SessionPluginAction::Panel(panel) => panel::Operation::Render(panel),
                    navak_ipc::SessionPluginAction::Command(command) => {
                        panel::Operation::Run(command)
                    }
                };
                (id, review, op, Some(session))
            }
            PluginRequest::RenderPanel { id, review, panel } => {
                (id, review, panel::Operation::Render(panel), None)
            }
            PluginRequest::RunCommand {
                id,
                review,
                command,
            } => (id, review, panel::Operation::Run(command), None),
            other => return self.apply(other).await,
        };
        owner
            .if_registered_owner(|| ())
            .ok_or_else(|| navak_ipc::roles::forbidden("plugins.manage"))?;
        if let Some(session) = &session {
            let parsed = uuid::Uuid::parse_str(session.as_str())
                .map_err(|_| RpcError::bad_request("invalid session id"))?;
            if parsed.to_string() != session.as_str() {
                return Err(RpcError::bad_request("invalid session id"));
            }
        }
        self.host_request_for(
            id,
            review,
            operation,
            Some(panel::Caller { owner, session }),
        )
        .await
    }

    pub(crate) async fn apply(&self, request: PluginRequest) -> Result<PluginResult, RpcError> {
        if matches!(
            request,
            PluginRequest::List { .. }
                | PluginRequest::ListPanels { .. }
                | PluginRequest::ListCommands { .. }
                | PluginRequest::RunCommand { .. }
                | PluginRequest::RenderPanel { .. }
        ) {
            return self.run(request).await;
        }
        let permit = self
            .worker
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| unavailable())?;
        let service = self.clone();
        // An accepted file read or SQLite commit can outlive a disconnected pipe.
        // Keep its memory slot until that work actually finishes.
        tokio::spawn(async move {
            let _permit = permit;
            service.run(request).await
        })
        .await
        .map_err(|_| unavailable())?
    }

    async fn run(&self, request: PluginRequest) -> Result<PluginResult, RpcError> {
        match request {
            PluginRequest::List { after } => {
                let rows = self
                    .store
                    .call(move |db| db.plugin_page(after.as_deref().unwrap_or("")))
                    .await
                    .map_err(|_| unavailable())?;
                let more = rows.len() > 32;
                let trust = self.current_trust().await?;
                let plugins = rows
                    .into_iter()
                    .take(32)
                    .map(|row| {
                        let r = record(&row)?;
                        Ok(view(
                            &r,
                            row.digest,
                            Some(&row.revision),
                            true,
                            r.trusted_by(&trust),
                        ))
                    })
                    .collect::<Result<Vec<_>, RpcError>>()?;
                let next_after = plugins.last().filter(|_| more).map(|last| last.id.clone());
                Ok(PluginResult::Page {
                    plugins,
                    next_after,
                })
            }
            PluginRequest::ListCommands { id, review } => {
                self.host_request(id, review, panel::Operation::ListCommands)
                    .await
            }
            PluginRequest::RunCommand {
                id,
                review,
                command,
            } => {
                self.host_request(id, review, panel::Operation::Run(command))
                    .await
            }
            PluginRequest::ListPanels { id, review } => {
                self.host_request(id, review, panel::Operation::ListPanels)
                    .await
            }
            PluginRequest::RenderPanel { id, review, panel } => {
                self.host_request(id, review, panel::Operation::Render(panel))
                    .await
            }
            PluginRequest::InSession { .. } => Err(navak_ipc::roles::forbidden("plugins.manage")),
            PluginRequest::Inspect { path } => self.selected(path, None).await,
            PluginRequest::Install { path, review } => self.selected(path, Some(review)).await,
            PluginRequest::SetEnabled {
                id,
                review,
                enabled,
            } => self.enabled(id, review, enabled).await,
        }
    }

    async fn selected(
        &self,
        path: String,
        confirmation: Option<String>,
    ) -> Result<PluginResult, RpcError> {
        let config = self.config.clone();
        let reviewed = tokio::task::spawn_blocking(move || {
            let path = Path::new(&path);
            if !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("navakplugin"))
            {
                return Err(RpcError::bad_request("choose a .navakplugin archive"));
            }
            verify(
                &config,
                read_file(path, PackageLimits::default().max_package_bytes)?,
            )
        })
        .await
        .map_err(|_| unavailable())??;
        let id = reviewed.package.manifest().id.clone();
        let old = self.existing(id.clone()).await?;
        let mut revision = old.as_ref().map(|r| r.revision.clone());
        let digest = reviewed.digest;
        if confirmation
            .as_ref()
            .is_some_and(|r| r != &receipt(&digest, revision.as_deref()))
        {
            return Err(stale());
        }
        let previous = old.as_ref().map(record).transpose()?;
        let next =
            PluginRecord::after_install(previous.as_ref(), &reviewed.package).map_err(|_| {
                RpcError::conflict("a different publisher or a newer version is installed")
            })?;
        let bytes = reviewed.bytes;
        let (bytes, same) = if let Some(existing) = old
            .as_ref()
            .filter(|r| r.digest == digest && previous.as_ref() == Some(&next))
        {
            let key = id.clone();
            let version = existing.revision.clone();
            self.store
                .call(move |db| {
                    let same = db.plugin_matches(&key, &version, &bytes)?;
                    Ok((bytes, same))
                })
                .await
                .map_err(|_| unavailable())?
        } else {
            (bytes, false)
        };
        if confirmation.is_some() && !same {
            let saved = serde_json::to_string(&next).map_err(|_| unavailable())?;
            let fingerprint = digest.clone();
            let written = self
                .store
                .call(move |db| {
                    db.install_plugin(
                        &id,
                        old.as_ref().map(|r| r.revision.as_str()),
                        &fingerprint,
                        &saved,
                        &bytes,
                    )
                })
                .await
                .map_err(|_| unavailable())?
                .ok_or_else(stale)?;
            revision = Some(written);
        }
        let trusted = next.trusted_by(&self.current_trust().await?);
        let mut info = view(
            &next,
            digest,
            revision.as_deref(),
            confirmation.is_some() || same,
            trusted,
        );
        if confirmation.is_none() && !same {
            info.enabled_after_install = Some(next.enabled && trusted);
        }
        Ok(PluginResult::Package { plugin: info })
    }

    async fn enabled(
        &self,
        id: String,
        review: String,
        enable: bool,
    ) -> Result<PluginResult, RpcError> {
        let old = self
            .existing(id.clone())
            .await?
            .ok_or_else(|| RpcError::not_found("plugin not installed"))?;
        let digest = old.digest.clone();
        if review != receipt(&digest, Some(&old.revision)) {
            return Err(stale());
        }
        let mut next = record(&old)?;
        if enable {
            let key = id.clone();
            let rev = old.revision.clone();
            let bytes = self
                .store
                .call(move |db| db.plugin_archive(&key, &rev))
                .await
                .map_err(|_| unavailable())?
                .ok_or_else(stale)?;
            let config = self.config.clone();
            let reviewed = tokio::task::spawn_blocking(move || verify(&config, bytes))
                .await
                .map_err(|_| unavailable())??;
            if reviewed.digest != digest || reviewed.package.manifest().id != id {
                return Err(stale());
            }
            next =
                PluginRecord::after_install(Some(&next), &reviewed.package).map_err(|_| stale())?;
            next.confirm(&reviewed.package.manifest().permissions)
                .map_err(|_| stale())?;
        } else {
            next.enabled = false;
        }
        let saved = serde_json::to_string(&next).map_err(|_| unavailable())?;
        let revision = self
            .store
            .call(move |db| db.set_plugin_record(&id, &old.revision, &saved))
            .await
            .map_err(|_| unavailable())?
            .ok_or_else(stale)?;
        Ok(PluginResult::Package {
            plugin: view(
                &next,
                digest,
                Some(&revision),
                true,
                next.trusted_by(&self.current_trust().await?),
            ),
        })
    }
}
