//! `skills.*`: the skills of Claude Code and Codex for the skills screen.
//!
//! Listing and switching read and write only the agents' own files (`skills` folders,
//! `skillOverrides` in Claude Code settings, `[[skills.config]]` in Codex `config.toml`)
//! through `navak-skills`, on a blocking thread. Installing is two calls: `skills.preview`
//! downloads a skill at one commit into the engine's own staging folder, checks every path
//! and scans it, and keeps it for a while under an id; `skills.install` moves that exact
//! copy into a skills folder only when the client repeats its content hash, and asks for
//! consent when the scan found something of high severity. Nothing from a skill is run.
//!
//! The user's folders are written only by `skills.set_state` and `skills.install`; tests
//! point every folder at a temporary one through `[skills]` in the settings.

mod github;
mod preview;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Component, Path, PathBuf, Prefix};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::secrets::Masking;
use navak_core::config::SkillsConfig;
use navak_core::model::AgentKind;
use navak_ipc::{
    ErrorCode, InstallSkill, ListSkills, PreviewSkill, RpcError, SetSkillState, SkillCatalog,
    SkillCatalogEntry, SkillFinding, SkillInfo, SkillInstalled, SkillList, SkillPreview,
    SkillPreviewFile, SkillRisk, SkillScope, SkillSource,
};
use navak_skills::catalog::{CatalogResponse, CommitId, FetchedSkill, SkillSourceRef};
use navak_skills::install::{self, InstallLimits, InstallRecord, InstallRequest, StagedSkill};
use navak_skills::inventory::{
    self, ClaudeRoots, CodexRoots, Inventory, InventoryRequest, SettingsLayer, SkillEntry,
    SkillScope as LibScope, SkillState,
};
use navak_skills::state::{self, ClaudeSkillState};
use navak_skills::{Scanner, Severity};

/// A boxed future of a skills result, so the remote side can sit behind a trait object.
pub(crate) type BoxFuture<'a, T> =
    Pin<Box<dyn Future<Output = navak_skills::Result<T>> + Send + 'a>>;

/// The network side: the catalog and the source of skill folders. A fake in tests.
pub(crate) trait SkillRemote: Send + Sync + std::fmt::Debug {
    /// Searches the catalog.
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, CatalogResponse>;
    /// Pins a skill to one folder and one commit: the default branch's commit when
    /// `commit` is absent, the folder named `skill` holding a `SKILL.md` when `path` is.
    fn resolve<'a>(
        &'a self,
        repo: &'a str,
        skill: Option<&'a str>,
        path: Option<&'a str>,
        commit: Option<CommitId>,
    ) -> BoxFuture<'a, (SkillSourceRef, CommitId)>;
    /// Downloads the folder at the commit.
    fn fetch<'a>(
        &'a self,
        source: &'a SkillSourceRef,
        commit: &'a CommitId,
    ) -> BoxFuture<'a, FetchedSkill>;
}

/// How long a preview is kept for `skills.install`.
const PREVIEW_TTL: Duration = Duration::from_secs(30 * 60);
/// Most previews kept at once; the oldest goes first.
const MAX_PREVIEWS: usize = 3;
/// Most bytes of skill files kept in memory by all previews together, well inside the
/// engine's memory budget.
const MAX_HELD_BYTES: u64 = 8 * 1024 * 1024;
/// Most text a preview reply carries, after invisible characters are written out; the
/// frame limit is 8 MiB.
const MAX_PREVIEW_TEXT_BYTES: usize = 3 * 1024 * 1024;
/// How long a download may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Limits on a downloaded skill: well under what one preview may hold.
pub(crate) const ENGINE_INSTALL_LIMITS: InstallLimits = InstallLimits {
    max_files: 300,
    max_file_bytes: 1024 * 1024,
    max_total_bytes: 4 * 1024 * 1024,
    max_depth: 12,
};

/// Where the skills of both agents live and where the network is.
#[derive(Debug, Clone)]
pub(crate) struct SkillsSettings {
    pub(crate) enabled: bool,
    /// Claude Code's folder (`~/.claude`).
    pub(crate) claude_dir: PathBuf,
    /// Codex's folder in use: `CODEX_HOME` when set, otherwise `~/.codex`.
    pub(crate) codex_dir: PathBuf,
    /// `~/.codex`, kept out of reach even when `CODEX_HOME` points elsewhere: Codex
    /// falls back to it as soon as the variable is unset.
    pub(crate) home_codex_dir: PathBuf,
    /// The folder with Codex's personal `skills` (`~/.agents`).
    pub(crate) agents_dir: PathBuf,
    /// The engine's own folder for downloads being checked.
    pub(crate) staging_dir: PathBuf,
    /// Where a skill replaced by an install is kept; never cleaned by the engine.
    pub(crate) backup_dir: PathBuf,
    pub(crate) catalog_url: String,
    pub(crate) github_api_url: String,
    pub(crate) github_raw_url: String,
}

impl SkillsSettings {
    /// The settings with the agents' own folders filled in from the environment.
    pub(crate) fn from_config(config: &SkillsConfig, data_dir: &Path) -> Self {
        let home = std::env::var_os("USERPROFILE")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .or_else(std::env::home_dir)
            .unwrap_or_default();
        let from_env = |name: &str, fallback: PathBuf| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map_or(fallback, PathBuf::from)
        };
        Self {
            enabled: config.enabled,
            claude_dir: config
                .claude_dir
                .clone()
                .unwrap_or_else(|| from_env("CLAUDE_CONFIG_DIR", home.join(".claude"))),
            codex_dir: config
                .codex_dir
                .clone()
                .unwrap_or_else(|| from_env("CODEX_HOME", home.join(".codex"))),
            home_codex_dir: home.join(".codex"),
            agents_dir: config
                .agents_dir
                .clone()
                .unwrap_or_else(|| home.join(".agents")),
            staging_dir: data_dir.join("skills-staging"),
            backup_dir: data_dir.join("skills-replaced"),
            catalog_url: config
                .catalog_url
                .clone()
                .unwrap_or_else(|| navak_skills::catalog::DEFAULT_CATALOG_URL.to_owned()),
            github_api_url: config
                .github_api_url
                .clone()
                .unwrap_or_else(|| github::DEFAULT_API_URL.to_owned()),
            github_raw_url: config
                .github_raw_url
                .clone()
                .unwrap_or_else(|| github::DEFAULT_RAW_URL.to_owned()),
        }
    }
}

struct Held {
    id: String,
    staged: StagedSkill,
    created: Instant,
    bytes: u64,
    needs_consent: bool,
    review: preview::Review,
}

/// The `skills.*` methods.
#[derive(Clone)]
pub(crate) struct SkillsOps {
    inner: Arc<Inner>,
}

struct Inner {
    settings: SkillsSettings,
    remote: Arc<dyn SkillRemote>,
    previews: Mutex<VecDeque<Held>>,
    installs: Mutex<()>,
    masking: Masking,
}

impl std::fmt::Debug for SkillsOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillsOps")
            .field("settings", &self.inner.settings)
            .finish_non_exhaustive()
    }
}

impl SkillsOps {
    /// Claude Code's settings folder, which holds its global `CLAUDE.md`.
    pub(crate) fn claude_dir(&self) -> &Path {
        &self.inner.settings.claude_dir
    }

    /// Codex's settings folder in use, which holds its global `AGENTS.md`.
    pub(crate) fn codex_dir(&self) -> &Path {
        &self.inner.settings.codex_dir
    }

    /// The methods over the real catalog and GitHub.
    pub(crate) fn new(settings: SkillsSettings, masking: Masking) -> Self {
        let remote = github::NetRemote::new(
            masking.known().clone(),
            settings.catalog_url.clone(),
            settings.github_api_url.clone(),
            settings.github_raw_url.clone(),
            ENGINE_INSTALL_LIMITS,
        );
        Self::with_remote(settings, Arc::new(remote), masking)
    }

    /// The methods over another remote side. Downloads a previous engine left in the
    /// staging folder are removed.
    pub(crate) fn with_remote(
        settings: SkillsSettings,
        remote: Arc<dyn SkillRemote>,
        masking: Masking,
    ) -> Self {
        // The folder is the engine's own; whatever is in it belongs to a preview of an
        // engine that is gone.
        if settings.staging_dir.is_dir() && !in_codex_dir(&settings, &settings.staging_dir) {
            let _ = std::fs::remove_dir_all(&settings.staging_dir);
        }
        Self {
            inner: Arc::new(Inner {
                settings,
                remote,
                masking,
                previews: Mutex::new(VecDeque::new()),
                installs: Mutex::new(()),
            }),
        }
    }

    fn settings(&self) -> Result<&SkillsSettings, RpcError> {
        let s = &self.inner.settings;
        if s.enabled {
            Ok(s)
        } else {
            Err(RpcError::new(
                ErrorCode::Unavailable,
                "skills are off in the settings ([skills] enabled = false)",
            ))
        }
    }

    /// `skills.list`.
    pub(crate) async fn list(&self, query: ListSkills) -> Result<SkillList, RpcError> {
        let settings = self.settings()?.clone();
        let cwd = query.cwd.as_deref().map(checked_cwd).transpose()?;
        let shared = self.inner.masking.known();
        let (revision, known) = shared.snapshot();
        let view = blocking(move || {
            let inv = inventory_for(&settings, cwd.as_deref(), Some(&known));
            Ok(list_view(&inv, &known))
        })
        .await
        .map_err(|error| self.mask_error(error))?;
        shared
            .at_generation(revision, |_| view)
            .ok_or_else(preview::changed)
    }

    /// `skills.set_state`. Only Claude Code's settings are written; Navak does not write
    /// into Codex's folder, so a Codex switch is refused.
    pub(crate) async fn set_state(&self, set: SetSkillState) -> Result<(), RpcError> {
        let settings = self.settings()?.clone();
        if set.agent == AgentKind::Codex {
            return Err(codex_settings_refused());
        }
        let cwd = set.cwd.as_deref().map(checked_cwd).transpose()?;
        blocking(move || set_state_blocking(&settings, cwd.as_deref(), &set)).await
    }

    /// `skills.search`.
    pub(crate) async fn search(
        &self,
        query: navak_ipc::SearchSkills,
    ) -> Result<SkillCatalog, RpcError> {
        self.settings()?;
        let shared = self.inner.masking.known();
        let (revision, known) = shared.snapshot();
        let raw = query.query.as_str();
        let trimmed = raw.trim();
        let cut = trimmed
            .char_indices()
            .nth(navak_ipc::MAX_SKILL_QUERY_CHARS)
            .map_or(trimmed.len(), |(byte, _)| byte);
        // The catalog trims its parameter once more, including spaces exposed by the cap.
        let text = trimmed[..cut].trim_end();
        if text.is_empty() {
            return Ok(SkillCatalog::default());
        }
        let start = raw.len() - raw.trim_start().len();
        let end = start + text.len();
        if known
            .find_ranges(raw)
            .into_iter()
            .any(|r| r.start < end && start < r.end)
        {
            return Err(RpcError::bad_request(
                "the search contains a protected value",
            ));
        }
        let changed = || {
            RpcError::new(
                ErrorCode::Conflict,
                "catalog masking changed; repeat the search",
            )
        };
        let search = shared
            .at_generation(revision, |_| self.inner.remote.search(text))
            .ok_or_else(changed)?;
        let result = search
            .await
            .map(|response| SkillCatalog {
                entries: response
                    .entries(&known)
                    .into_iter()
                    .map(|e| SkillCatalogEntry {
                        id: e.id,
                        repo: e.source,
                        skill: e.skill_id,
                        name: e.name,
                        installs: e.installs,
                    })
                    .collect(),
            })
            .map_err(|error| {
                // Remote diagnostics may already have quoted, shortened or escaped a private field.
                RpcError::new(skills_error_code(&error), "skill catalog search failed")
            });
        shared
            .at_generation(revision, |_| result)
            .ok_or_else(changed)?
    }

    /// `skills.preview`.
    pub(crate) async fn preview(&self, query: PreviewSkill) -> Result<SkillPreview, RpcError> {
        self.preview_inner(query)
            .await
            .map_err(|error| self.mask_error(error))
    }

    fn mask_error(&self, mut error: RpcError) -> RpcError {
        error.message = self.inner.masking.mask(&error.message);
        error
    }

    async fn preview_inner(&self, query: PreviewSkill) -> Result<SkillPreview, RpcError> {
        let settings = self.settings()?.clone();
        let known = self.inner.masking.known().current();
        preview::check_identity(
            &known,
            std::iter::once(query.repo.as_str())
                .chain(query.skill.as_deref())
                .chain(query.path.as_deref())
                .chain(query.commit.as_deref())
                .chain(query.cwd.as_deref()),
        )?;
        if !navak_skills::catalog::is_repo(&query.repo) {
            return Err(RpcError::bad_request(
                "`repo` must be a GitHub repository, owner/name",
            ));
        }
        if let Some(path) = &query.path {
            navak_skills::paths::check_relative_path(path).map_err(skills_error)?;
        }
        if query.path.is_none() && query.skill.is_none() {
            return Err(RpcError::bad_request("name `skill` or `path`"));
        }
        let commit = query
            .commit
            .as_deref()
            .map(CommitId::parse)
            .transpose()
            .map_err(skills_error)?;
        let remote = &self.inner.remote;
        let fetched = tokio::time::timeout(FETCH_TIMEOUT, async {
            let (source, commit) = remote
                .resolve(
                    &query.repo,
                    query.skill.as_deref(),
                    query.path.as_deref(),
                    commit,
                )
                .await
                .map_err(skills_error)?;
            let latest = self.inner.masking.known().current();
            preview::check_identity(
                &latest,
                [source.repo.as_str(), source.path.as_str(), commit.as_str()],
            )?;
            let fetched = remote.fetch(&source, &commit).await.map_err(skills_error)?;
            Ok::<_, RpcError>((source, commit, fetched))
        })
        .await
        .map_err(|_| RpcError::new(ErrorCode::Unavailable, "the download took too long"))??;
        let (source, commit, fetched) = fetched;
        let cwd = query.cwd.as_deref().map(checked_cwd).transpose()?;
        let staging = settings.staging_dir.clone();
        let roots = existing_roots(&settings, cwd.as_deref());
        let service = self.clone();
        let (view, generation) = blocking(move || {
            refuse_codex_dir(&settings, &staging)?;
            let shared = service.inner.masking.known();
            let (generation, known) = shared.snapshot();
            preview::check_identity(
                &known,
                fetched.entries.iter().map(|entry| entry.path.as_str()),
            )?;
            let scanner = Scanner::builtin()
                .map_err(skills_error)?
                .with_known(known.clone());
            let staged = install::prepare(
                fetched,
                source,
                &commit,
                &staging,
                &ENGINE_INSTALL_LIMITS,
                &scanner,
            )
            .map_err(skills_error)?;
            // Dropping `staged` on refusal removes its staging folder.
            check_text_files(&staged)?;
            let name = &staged.card().install_name;
            for root in &roots {
                preview::check_identity(&known, [root.join(name).to_string_lossy().as_ref()])?;
            }
            let replaces: Vec<String> = roots
                .iter()
                .map(|root| root.join(name))
                .filter(|dir| std::fs::symlink_metadata(dir).is_ok())
                .map(|dir| dir.display().to_string())
                .collect();
            let id = uuid::Uuid::new_v4().simple().to_string();
            let view = preview_view(&id, &staged, &staged.card().report, &known, &replaces)?;
            let review = preview::Review::new(generation, &view)?;
            let bytes = staged.card().skill.total_size();
            service.hold(Held {
                id,
                staged,
                created: Instant::now(),
                bytes,
                needs_consent: view.needs_risk_consent,
                review,
            });
            Ok((view, generation))
        })
        .await?;
        if generation != self.inner.masking.known().generation() {
            let service = self.clone();
            let id = view.preview_id.clone();
            blocking(move || {
                service.lock_previews().retain(|held| held.id != id);
                Ok(())
            })
            .await?;
            return Err(preview::changed());
        }
        Ok(view)
    }

    fn hold(&self, held: Held) {
        let dropped = {
            let mut previews = self.lock_previews();
            let mut dropped: Vec<Held> = Vec::new();
            while let Some(i) = previews
                .iter()
                .position(|h| h.created.elapsed() >= PREVIEW_TTL)
            {
                dropped.extend(previews.remove(i));
            }
            while !previews.is_empty()
                && (previews.len() >= MAX_PREVIEWS
                    || previews.iter().map(|h| h.bytes).sum::<u64>() + held.bytes > MAX_HELD_BYTES)
            {
                dropped.extend(previews.pop_front());
            }
            previews.push_back(held);
            dropped
        };
        // The staging worker drops expired copies after releasing the queue lock.
        drop(dropped);
    }

    fn lock_previews(&self) -> std::sync::MutexGuard<'_, VecDeque<Held>> {
        self.inner
            .previews
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How many previews are kept now.
    #[cfg(test)]
    pub(crate) fn held_previews(&self) -> usize {
        self.lock_previews().len()
    }

    /// `skills.install`.
    pub(crate) async fn install(&self, req: InstallSkill) -> Result<SkillInstalled, RpcError> {
        self.install_inner(req)
            .await
            .map_err(|error| self.mask_error(error))
    }

    async fn install_inner(&self, req: InstallSkill) -> Result<SkillInstalled, RpcError> {
        let settings = self.settings()?.clone();
        let cwd = req.cwd.as_deref().map(checked_cwd).transpose()?;
        let target_root = {
            let settings = settings.clone();
            let (agent, scope) = (req.agent, req.scope);
            blocking(move || {
                let root = install_root(&settings, agent, scope, cwd.as_deref())?;
                refuse_codex_dir(&settings, &settings.backup_dir)?;
                Ok(root)
            })
            .await?
        };
        let staged = {
            let mut previews = self.lock_previews();
            let Some(i) = previews.iter().position(|h| h.id == req.preview_id) else {
                return Err(RpcError::not_found(
                    "no such preview; it may have expired, preview the skill again",
                ));
            };
            let held = &previews[i];
            if held.created.elapsed() >= PREVIEW_TTL {
                drop(previews.remove(i));
                return Err(RpcError::not_found(
                    "the preview expired; preview the skill again",
                ));
            }
            if held.staged.card().hash != req.hash {
                return Err(RpcError::new(
                    ErrorCode::Changed,
                    "the hash differs from the preview; nothing was installed",
                ));
            }
            if held.needs_consent && !req.accept_risks {
                return Err(RpcError::new(
                    ErrorCode::ConfirmationRequired,
                    "the preview found something of high severity, a file it cannot show or \
                     left text out; install with accept_risks after reading it",
                ));
            }
            let target = target_root.join(&held.staged.card().install_name);
            if !req.overwrite && std::fs::symlink_metadata(&target).is_ok() {
                // Checked before the preview is taken, so it stays for an install with
                // `overwrite` or into another folder.
                return Err(RpcError::conflict(format!(
                    "{} already exists; install with overwrite to replace it (it is kept in a \
                     backup)",
                    target.display()
                )));
            }
            previews.remove(i)
        };
        let Some(held) = staged else {
            return Err(RpcError::not_found("no such preview"));
        };
        // The library's own replacement would delete the old folder; the engine moves it
        // to a backup first and installs into the freed place.
        let request = InstallRequest {
            target_root: target_root.clone(),
            expected_hash: req.hash,
            overwrite: req.overwrite,
        };
        let service = self.clone();
        let masking = self.inner.masking.clone();
        let (record, backup) = blocking(move || {
            let _install = service
                .inner
                .installs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            put_in_place(&settings, held, &request, service.inner.masking.known())
        })
        .await?;
        Ok(masking
            .known()
            .with_current(|known| install_receipt(record, backup, known)))
    }
}

// This receipt describes an operation that has already committed. New masks may conceal
// details, but cannot turn a successful install into a failure that the caller might repeat.
fn install_receipt(
    record: InstallRecord,
    backup: Option<PathBuf>,
    known: &navak_redact::KnownSecrets,
) -> SkillInstalled {
    let show = |field: &str| known.redact(field, navak_redact::Lang::En).text;
    SkillInstalled {
        replaced_backup: backup.map(|b| show(&b.to_string_lossy())),
        name: show(&record.name),
        dir: show(&record.dir.to_string_lossy()),
        repo: show(&record.source.repo),
        path: show(&record.source.path),
        commit: show(record.commit.as_str()),
        hash: show(&record.hash),
    }
}

fn put_in_place(
    settings: &SkillsSettings,
    held: Held,
    request: &InstallRequest,
    shared: &navak_redact::SharedKnown,
) -> Result<(InstallRecord, Option<PathBuf>), RpcError> {
    let root = &request.target_root;
    refuse_codex_dir(settings, root)?;
    refuse_codex_dir(settings, &settings.backup_dir)?;
    let (revision, known) = shared.snapshot();
    let name = &held.staged.card().install_name;
    let target = root.join(name);
    let backup = backup_path(&settings.backup_dir, name);
    preview::check_identity(&known, [target.to_string_lossy().as_ref()])?;
    held.review.check(&held, revision, &known)?;
    let created = held.created;
    let replace_reviewed = request.overwrite && held.review.listed_replacement(&target);
    let _ = install::cleanup_leftovers(root);
    held.staged
        .with_verified_copy(request, |ready| {
            // All copying, hashing and scanning have completed; check the actual destinations
            // again before the pair of renames making the reviewed skill visible.
            refuse_codex_dir(settings, root)?;
            refuse_codex_dir(settings, &settings.backup_dir)?;
            if request.overwrite && std::fs::symlink_metadata(&target).is_ok() {
                preview::check_identity(&known, [backup.to_string_lossy().as_ref()])?;
                if !replace_reviewed {
                    return Err(RpcError::conflict(
                        "the replacement was not listed; preview the skill again",
                    ));
                }
                std::fs::create_dir_all(&settings.backup_dir).map_err(|_| {
                    RpcError::internal("the replacement backup folder is unavailable")
                })?;
            }
            publish_reviewed(
                ready,
                &target,
                backup,
                replace_reviewed,
                created,
                shared,
                revision,
            )
        })
        .map_err(skills_error)?
}

fn publish_reviewed(
    ready: install::VerifiedCopy<'_>,
    target: &Path,
    backup: PathBuf,
    overwrite: bool,
    created: Instant,
    shared: &navak_redact::SharedKnown,
    revision: u64,
) -> Result<(InstallRecord, Option<PathBuf>), RpcError> {
    shared
        .at_generation(revision, |known| {
            if created.elapsed() >= PREVIEW_TTL {
                return Err(RpcError::not_found(
                    "the preview expired; preview the skill again",
                ));
            }
            let backup = if std::fs::symlink_metadata(target).is_ok() {
                if !overwrite {
                    return Err(RpcError::conflict(
                        "the destination now exists; preview the replacement again",
                    ));
                }
                preview::check_identity(known, [backup.to_string_lossy().as_ref()])?;
                if std::fs::symlink_metadata(&backup).is_ok() {
                    return Err(RpcError::conflict("the backup destination already exists"));
                }
                std::fs::rename(target, &backup).map_err(|_| {
                    RpcError::conflict("could not move the prior skill to its backup")
                })?;
                Some(backup)
            } else {
                None
            };
            match ready.publish() {
                Ok(record) => Ok((record, backup)),
                Err(error) => {
                    if let Some(backup) = &backup
                        && std::fs::rename(backup, target).is_err()
                    {
                        return Err(RpcError::internal(format!(
                            "could not restore the previous skill; it is kept at {}",
                            backup.display()
                        )));
                    }
                    Err(skills_error(error))
                }
            }
        })
        .ok_or_else(preview::changed)?
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| RpcError::internal(format!("skills task failed: {e}")))?
}

fn backup_path(backup_root: &Path, name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    backup_root.join(format!("{name}-{stamp}"))
}

/// Folders where a skill of the same name would be replaced.
fn existing_roots(settings: &SkillsSettings, cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = vec![
        settings.claude_dir.join("skills"),
        settings.agents_dir.join("skills"),
    ];
    if let Some(cwd) = cwd {
        roots.push(cwd.join(".claude").join("skills"));
        roots.push(cwd.join(".agents").join("skills"));
    }
    roots
}

/// Extensions of files that must be readable text; anything else that is not UTF-8 is
/// shown as a binary file.
const TEXT_EXTENSIONS: &[&str] = &[
    "md", "markdown", "mdx", "txt", "text", "rst", "json", "jsonc", "json5", "yaml", "yml", "toml",
    "ini", "cfg", "conf", "csv", "tsv", "xml", "html", "htm", "svg", "css", "sh", "bash", "zsh",
    "fish", "ps1", "psm1", "psd1", "bat", "cmd", "py", "rb", "pl", "lua", "js", "mjs", "cjs", "ts",
    "tsx", "jsx", "go", "rs", "java", "kt", "c", "h", "cpp", "hpp", "cs", "sql", "r", "tex", "env",
];

/// Whether a file must be text: `SKILL.md`, a file without an extension, or one of
/// [`TEXT_EXTENSIONS`].
fn should_be_text(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        None | Some(("", _)) => true,
        Some((_, ext)) => TEXT_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()),
    }
}

/// Refuses a skill with a file that should be text but is not UTF-8: the agent would read
/// it with the bad bytes replaced, so its text would be something the preview never showed.
fn check_text_files(staged: &StagedSkill) -> Result<(), RpcError> {
    for f in &staged.card().skill.files {
        if let Some(bytes) = &f.contents
            && std::str::from_utf8(bytes).is_err()
            && should_be_text(&f.path)
        {
            return Err(RpcError::bad_request(format!(
                "{} should be text but is not UTF-8; the skill cannot be shown whole, so it is \
                 not offered",
                f.path
            )));
        }
    }
    Ok(())
}

/// Text as the preview shows it: invisible, bidirectional and control characters written
/// out (`⟨U+202E⟩`), but line breaks (`\n`, `\r\n`) and tabs kept, so the text reads as
/// the file does. A lone `\r` is shown, since it can hide what precedes it.
fn visible_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        let last = lines.peek().is_none();
        match line.strip_suffix('\r') {
            Some(body) if !last => {
                out.push_str(&navak_skills::scan::make_visible(body));
                out.push('\r');
            }
            _ => out.push_str(&navak_skills::scan::make_visible(line)),
        }
        if !last {
            out.push('\n');
        }
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A working folder from a client: an absolute path on a drive, without `..`, that is
/// an existing folder. Network shares and device paths are refused.
pub(crate) fn checked_cwd(raw: &str) -> Result<PathBuf, RpcError> {
    let path = PathBuf::from(raw);
    let mut parts = path.components();
    let on_drive = matches!(
        parts.next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))
    ) && matches!(parts.next(), Some(Component::RootDir));
    if !on_drive {
        return Err(RpcError::bad_request(
            "`cwd` must be an absolute folder on a drive",
        ));
    }
    if parts.any(|c| !matches!(c, Component::Normal(_))) {
        return Err(RpcError::bad_request("`cwd` must not contain `.` or `..`"));
    }
    if !std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
        return Err(RpcError::not_found("`cwd` is not an existing folder"));
    }
    Ok(path)
}

/// Navak never writes into Codex's own folder (`~/.codex`, `CODEX_HOME`).
fn codex_settings_refused() -> RpcError {
    RpcError::new(
        ErrorCode::Unavailable,
        "Navak does not change Codex's settings; switch Codex skills in Codex itself \
         ([[skills.config]] in its config.toml)",
    )
}

/// `path` as the file system sees it: the longest existing ancestor is canonicalized,
/// which settles links, junctions, short 8.3 names and letter case, and the part that
/// does not exist yet is appended as given.
fn resolved(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut current = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(current) {
            return tail.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The components of `path` in a form compared without regard to letter case, with
/// `C:` and `\\?\C:` taken as the same drive.
fn comparable(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Prefix(p) => Some(match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    format!("{}:", char::from(d).to_ascii_lowercase())
                }
                _ => p.as_os_str().to_string_lossy().to_lowercase(),
            }),
            Component::RootDir | Component::CurDir => None,
            Component::ParentDir => Some("..".to_owned()),
            Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
        })
        .collect()
}

/// Whether `path` is `dir` or lies under it once both are resolved on disk; the
/// spelling of either path (case, short names, links on the way) does not matter.
fn is_inside(path: &Path, dir: &Path) -> bool {
    comparable(&resolved(path)).starts_with(&comparable(&resolved(dir)))
}

/// Whether `path` lies in Codex's folder in use or in `~/.codex`: both are guarded, since
/// Codex goes back to `~/.codex` as soon as `CODEX_HOME` is unset.
fn in_codex_dir(settings: &SkillsSettings, path: &Path) -> bool {
    is_inside(path, &settings.codex_dir) || is_inside(path, &settings.home_codex_dir)
}

/// Refuses a write to `target` when it would land in Codex's own folder.
fn refuse_codex_dir(settings: &SkillsSettings, target: &Path) -> Result<(), RpcError> {
    if in_codex_dir(settings, target) {
        Err(RpcError::new(
            ErrorCode::Unavailable,
            "Navak does not write into Codex's own folder",
        ))
    } else {
        Ok(())
    }
}

/// The folder an install goes to; touches the disk to resolve it, so call it off the
/// async threads.
fn install_root(
    settings: &SkillsSettings,
    agent: AgentKind,
    scope: SkillScope,
    cwd: Option<&Path>,
) -> Result<PathBuf, RpcError> {
    let project = || cwd.ok_or_else(|| RpcError::bad_request("a project install needs `cwd`"));
    let root = match (agent, scope) {
        (AgentKind::Claude, SkillScope::User) => settings.claude_dir.join("skills"),
        (AgentKind::Claude, SkillScope::Project) => project()?.join(".claude").join("skills"),
        (AgentKind::Codex, SkillScope::User) => settings.agents_dir.join("skills"),
        (AgentKind::Codex, SkillScope::Project) => project()?.join(".agents").join("skills"),
        (AgentKind::Other(_), _) => {
            return Err(RpcError::bad_request(
                "skills are installed for Claude Code or Codex",
            ));
        }
    };
    refuse_codex_dir(settings, &root)?;
    Ok(root)
}

/// The repository root above `cwd`, by its `.git`.
fn repo_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
}

fn read_layer(path: PathBuf, problems: &mut Vec<(PathBuf, String)>) -> Option<SettingsLayer> {
    match state::read_snapshot(&path) {
        Ok(s) if s.existed => Some(SettingsLayer {
            path: Some(path),
            text: s.text,
        }),
        Ok(_) => None,
        Err(e) => {
            problems.push((path, e.to_string()));
            None
        }
    }
}

fn inventory_for(
    settings: &SkillsSettings,
    cwd: Option<&Path>,
    known: Option<&navak_redact::KnownSecrets>,
) -> Inventory {
    let mut problems = Vec::new();
    let mut layers = Vec::new();
    let mut paths = vec![settings.claude_dir.join("settings.json")];
    if let Some(cwd) = cwd {
        paths.push(cwd.join(".claude").join("settings.json"));
        paths.push(cwd.join(".claude").join("settings.local.json"));
    }
    for path in paths {
        layers.extend(read_layer(path, &mut problems));
    }
    let codex_config = read_layer(settings.codex_dir.join("config.toml"), &mut problems);
    // Without a working folder no project is listed: the engine's own staging folder
    // never holds `.claude` or `.agents`.
    let no_project = settings.staging_dir.join("no-project");
    let request = InventoryRequest {
        cwd: cwd.map_or(no_project, Path::to_path_buf),
        repo_root: cwd.and_then(repo_root),
        claude: Some(ClaudeRoots {
            managed_skills: None,
            user_skills: Some(settings.claude_dir.join("skills")),
            plugin_dirs: Vec::new(),
            settings: layers,
        }),
        codex: Some(CodexRoots {
            admin_skills: None,
            user_skills: Some(settings.agents_dir.join("skills")),
            config: codex_config.map(|l| l.text),
        }),
    };
    let mut inv = inventory::list_skills_filtered(&request, |bytes, truncated| {
        let Some(known) = known.filter(|k| !k.is_empty()) else {
            return false;
        };
        if truncated {
            return true;
        }
        let raw = String::from_utf8_lossy(bytes);
        known.matches(&raw)
    });
    inv.problems.extend(problems);
    inv
}

/// The short code of a serialized enum value: its string, or its only key.
fn code_of<T: serde::Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(serde_json::Value::Object(map)) => map.keys().next().cloned().unwrap_or_default(),
        _ => String::new(),
    }
}

fn agent_of(agent: inventory::Agent) -> AgentKind {
    match agent {
        inventory::Agent::ClaudeCode => AgentKind::Claude,
        inventory::Agent::Codex => AgentKind::Codex,
    }
}

fn state_text(state: SkillState) -> String {
    match state {
        SkillState::ClaudeCode { state } => state.as_str().to_owned(),
        SkillState::Codex { enabled } => if enabled { "on" } else { "off" }.to_owned(),
    }
}

fn info_of(e: &SkillEntry) -> SkillInfo {
    let (source, project_dir, plugin) = match &e.scope {
        LibScope::Admin => (SkillSource::Admin, None, None),
        LibScope::User => (SkillSource::User, None, None),
        LibScope::Synced => (SkillSource::Synced, None, None),
        LibScope::Project { dir } => (SkillSource::Project, Some(dir.display().to_string()), None),
        LibScope::Plugin { plugin } => (SkillSource::Plugin, None, Some(plugin.clone())),
    };
    SkillInfo {
        agent: agent_of(e.agent),
        source,
        project_dir,
        plugin,
        dir: e.dir.display().to_string(),
        skill_md: e.skill_md.display().to_string(),
        name: e.name.clone(),
        description: e.description.clone(),
        state: state_text(e.state),
        toggleable: e.toggleable,
        is_link: e.is_link,
        shadowed_by: e.shadowed_by.as_ref().map(|p| p.display().to_string()),
        listing_chars: e.listing_chars as u64,
        body_chars: e.body_chars as u64,
        notes: e.notes.iter().map(code_of).collect(),
    }
}

fn list_view(inv: &Inventory, known: &navak_redact::KnownSecrets) -> SkillList {
    let mut out = SkillList::default();
    let mut hidden = false;
    for entry in &inv.entries {
        let mut info = info_of(entry);
        let identity = [info.name.as_str(), &info.dir, &info.skill_md]
            .into_iter()
            .chain(info.project_dir.as_deref())
            .chain(info.plugin.as_deref())
            .chain(info.shadowed_by.as_deref());
        if preview::check_identity(known, identity).is_err() {
            hidden = true;
            continue;
        }
        info.description = known.redact(&info.description, navak_redact::Lang::En).text;
        out.skills.push(info);
    }
    for (path, why) in &inv.problems {
        if known.is_empty() {
            out.problems.push(format!("{}: {why}", path.display()));
            continue;
        }
        // Parser diagnostics can contain a clipped excerpt; the original span is no longer available.
        let location = path.to_string_lossy();
        if !location.is_empty() && !known.matches(&location) {
            out.problems
                .push(format!("{location}: could not list every skill or setting"));
        } else {
            out.problems
                .push("could not show a skill or setting safely".to_owned());
        }
    }
    if hidden {
        out.problems
            .push("a skill whose identity cannot be shown safely was omitted".to_owned());
    }
    out
}

fn set_state_blocking(
    settings: &SkillsSettings,
    cwd: Option<&Path>,
    set: &SetSkillState,
) -> Result<(), RpcError> {
    let inv = inventory_for(settings, cwd, None);
    let lib_agent = match set.agent {
        AgentKind::Claude => inventory::Agent::ClaudeCode,
        AgentKind::Codex => inventory::Agent::Codex,
        AgentKind::Other(_) => {
            return Err(RpcError::bad_request(
                "skills are switched for Claude Code or Codex",
            ));
        }
    };
    let copies: Vec<&SkillEntry> = inv
        .copies(lib_agent, &set.name)
        .filter(|e| e.toggleable)
        .collect();
    let entry = match &set.skill_md {
        Some(md) => copies
            .iter()
            .find(|e| e.skill_md.as_os_str() == std::ffi::OsStr::new(md))
            .copied(),
        None => copies.first().copied(),
    };
    let Some(entry) = entry else {
        return Err(RpcError::not_found(format!(
            "no skill {:?} that can be switched is listed for this agent and folder",
            set.name
        )));
    };
    let (file, new_text) = match set.agent {
        AgentKind::Claude => {
            let wanted = ClaudeSkillState::parse(&set.state).ok_or_else(|| {
                RpcError::bad_request("`state` must be on, name-only, user-invocable-only or off")
            })?;
            let file = match set.scope.unwrap_or(SkillScope::User) {
                SkillScope::User => settings.claude_dir.join("settings.json"),
                SkillScope::Project => cwd
                    .ok_or_else(|| RpcError::bad_request("a project switch needs `cwd`"))?
                    .join(".claude")
                    .join("settings.local.json"),
            };
            refuse_codex_dir(settings, &file)?;
            let snapshot = state::read_snapshot(&file).map_err(skills_error)?;
            let text = state::set_claude_override(&snapshot.text, &entry.name, wanted)
                .map_err(skills_error)?;
            (snapshot, text)
        }
        AgentKind::Codex | AgentKind::Other(_) => return Err(codex_settings_refused()),
    };
    state::write_atomic(&file, &new_text).map_err(skills_error)
}

fn risk_of(severity: Severity) -> SkillRisk {
    match severity {
        Severity::Low => SkillRisk::Low,
        Severity::Medium => SkillRisk::Medium,
        Severity::High => SkillRisk::High,
    }
}

fn preview_view(
    id: &str,
    staged: &StagedSkill,
    report: &navak_skills::scan::ScanReport,
    known: &navak_redact::KnownSecrets,
    replaces: &[String],
) -> Result<SkillPreview, RpcError> {
    let card = staged.card();
    preview::check_identity(
        known,
        [
            id,
            card.source.repo.as_str(),
            card.source.path.as_str(),
            card.commit.as_str(),
            card.install_name.as_str(),
            card.hash.as_str(),
        ]
        .into_iter()
        .chain(replaces.iter().map(String::as_str))
        .chain(card.skill.files.iter().map(|file| file.path.as_str())),
    )?;
    let mut budget = MAX_PREVIEW_TEXT_BYTES;
    let mut omitted = false;
    let mut binaries: Vec<String> = Vec::new();
    let mut protected = std::collections::HashSet::new();
    let files = card
        .skill
        .files
        .iter()
        .map(|f| {
            let mut file = SkillPreviewFile {
                path: f.path.clone(),
                size: f.size,
                text: None,
                binary: false,
                text_omitted: false,
                sha256: None,
            };
            match f.contents.as_deref().map(|b| (b, std::str::from_utf8(b))) {
                Some((bytes, Ok(text))) => {
                    let visible = visible_text(text);
                    let secret =
                        known.matches(text) || (visible != text && known.matches(&visible));
                    if secret {
                        protected.insert(f.path.as_str());
                    }
                    if visible.len() <= budget && !secret {
                        budget -= visible.len();
                        file.text = Some(visible);
                    } else {
                        file.text_omitted = true;
                        file.sha256 = Some(sha256_hex(bytes));
                        omitted = true;
                    }
                }
                // Text files that are not UTF-8 were refused before; this is a binary file.
                Some((bytes, Err(_))) => {
                    file.binary = true;
                    file.sha256 = Some(sha256_hex(bytes));
                    binaries.push(f.path.clone());
                }
                None => {
                    file.text_omitted = true;
                    omitted = true;
                }
            }
            if let Some(hash) = &file.sha256 {
                preview::check_identity(known, [hash.as_str()])?;
            }
            Ok(file)
        })
        .collect::<Result<Vec<_>, RpcError>>()?;
    let mut max = report.max_severity();
    let mut findings: Vec<SkillFinding> = binaries
        .iter()
        .map(|path| SkillFinding {
            category: "executable".to_owned(),
            severity: SkillRisk::High,
            rule: "binary-not-shown".to_owned(),
            message: "a binary file; its contents cannot be shown".to_owned(),
            file: path.clone(),
            line: None,
            excerpt: None,
        })
        .collect();
    if !binaries.is_empty() {
        max = Some(Severity::High);
    }
    findings.extend(report.findings.iter().map(|f| {
        SkillFinding {
            category: code_of(&f.category),
            severity: risk_of(f.severity),
            rule: f.rule.clone(),
            message: known.redact(&f.message, navak_redact::Lang::En).text,
            file: f.file.clone(),
            line: f.line.map(|l| l as u64),
            excerpt: f
                .excerpt
                .as_ref()
                .filter(|_| !protected.contains(f.file.as_str()))
                .map(|text| known.redact(text, navak_redact::Lang::En).text),
        }
    }));
    // Both explicit YAML fields and clipped fallbacks can contain part of a multiline match.
    let manifest_omitted = files
        .iter()
        .any(|f| f.path == navak_skills::skill::SKILL_MD && f.text_omitted);
    let fallback = card
        .skill
        .frontmatter
        .description
        .as_deref()
        .is_none_or(|s| s.trim().is_empty());
    let description =
        if protected.contains(navak_skills::skill::SKILL_MD) || (manifest_omitted && fallback) {
            String::new()
        } else {
            known
                .redact(&card.skill.description, navak_redact::Lang::En)
                .text
        };
    Ok(SkillPreview {
        preview_id: id.to_owned(),
        repo: card.source.repo.clone(),
        path: card.source.path.clone(),
        commit: card.commit.as_str().to_owned(),
        name: card.install_name.clone(),
        description,
        hash: card.hash.clone(),
        files,
        findings,
        findings_suppressed: report.suppressed_total() as u64,
        max_risk: max.map(risk_of),
        notes: card.skill.notes.iter().map(code_of).collect(),
        needs_risk_consent: max == Some(Severity::High) || omitted,
        replaces: replaces.to_vec(),
        expires_in_secs: PREVIEW_TTL.as_secs(),
    })
}

/// The protocol error for a `navak-skills` failure.
fn skills_error_code(err: &navak_skills::Error) -> ErrorCode {
    use navak_skills::Error as E;
    match err {
        E::Limit(_) => ErrorCode::TooLarge,
        E::UnsafePath { .. }
        | E::MissingSkillMd(_)
        | E::InvalidName { .. }
        | E::InvalidCommit(_)
        | E::Catalog(_)
        | E::Settings(_) => ErrorCode::BadRequest,
        E::Network(_) | E::Status(_) => ErrorCode::Unavailable,
        E::AlreadyExists(_) | E::Conflict(_) | E::LinkedFile { .. } => ErrorCode::Conflict,
        E::HashMismatch => ErrorCode::Changed,
        _ => ErrorCode::Internal,
    }
}

pub(crate) fn skills_error(err: navak_skills::Error) -> RpcError {
    use navak_skills::Error as E;
    let code = skills_error_code(&err);
    // Formatting untrusted identity text with Debug can split or escape a known value.
    let message = match err {
        E::UnsafePath { reason, .. } => format!("unsafe skill path: {reason}"),
        E::InvalidName { reason, .. } => format!("invalid skill name: {reason}"),
        E::InvalidCommit(_) => "invalid skill commit".to_owned(),
        other => other.to_string(),
    };
    RpcError::new(code, message)
}
