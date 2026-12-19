//! Owner/project masks and wire-size checks for a single approved document.
use super::*;
use navak_files::{PinnedLocalFile, RelPath, Root};
use navak_preview::config::{self, LaunchFile, Source};
use navak_redact::LiveRedactor;
use navak_store::PreviewTarget;
use serde_json::Value;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub(super) struct Read {
    root: PathBuf,
    source: Source,
    target: PreviewTarget,
    pub(super) live: Arc<LiveRedactor>,
    generation: u64,
    policy: (crate::tool_rules::ToolRules, uuid::Uuid),
    pub(super) project: Arc<dyn navak_preview::PreviewMask>,
}
impl Read {
    pub(super) fn new(
        root: PathBuf,
        live: Arc<LiveRedactor>,
        generation: u64,
        policy: (crate::tool_rules::ToolRules, uuid::Uuid),
        target: PreviewTarget,
    ) -> Result<Self, RpcError> {
        let file = reviewed_file(&root, target).ok_or_else(stale)?;
        let project = file.project_mask(live.clone());
        if live.known().generation() != generation
            || policy
                .0
                .checked_policy()
                .is_none_or(|(rev, _)| rev != policy.1)
        {
            return Err(stale());
        }
        Ok(Self {
            root,
            source: file.source,
            target,
            live,
            generation,
            project,
            policy,
        })
    }
    pub(super) fn fit(&self, text: &str) -> Result<Value, RpcError> {
        let text = navak_browser_tools::fit_marked_snapshot(text, |t| {
            navak_mcp::snapshot_result_bytes(t) <= navak_browser_tools::MAX_OUTPUT_BYTES
        })
        .ok_or_else(stale)?;
        if self.project.mask_text(&text) != text {
            return Err(stale());
        }
        Ok(Value::String(text))
    }
    pub(super) fn checked_file(&self, value: &Value) -> Option<PinnedLaunch> {
        let file = PinnedLaunch::open(&self.root, self.source)?;
        let current = reviewed_file(&self.root, self.target)?;
        if current.source != self.source {
            return None;
        }
        let current = current.project_mask(self.live.clone());
        let text = value.as_str()?;
        let encoded = navak_mcp::snapshot_result_json(text)?;
        (current.mask_text(text) == text && current.mask_text(&encoded) == encoded).then_some(file)
    }
    pub(super) fn release<T>(
        &self,
        deadline: Instant,
        release: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let mut result = None;
        self.policy.0.at_revision(self.policy.1, || {
            result = self
                .live
                .known()
                .at_generation(self.generation, |_| {
                    if Instant::now() < deadline {
                        release()
                    } else {
                        None
                    }
                })
                .flatten()
        });
        result
    }
}
fn reviewed_file(root: &Path, target: PreviewTarget) -> Option<LaunchFile> {
    let file = config::load(root).ok()??;
    let current = file.servers.iter().any(|server| {
        crate::preview_config::review::launch_target(root, file.source, server) == Some(target)
    });
    current.then_some(file)
}

pub(super) struct PinnedLaunch {
    selected: PinnedLocalFile,
    _deny_writes: std::fs::File,
    preferred: Option<(Root, RelPath)>,
}
impl PinnedLaunch {
    fn open(root: &Path, source: Source) -> Option<Self> {
        let relative = match source {
            Source::NavakToml => config::LAUNCH_TOML,
            Source::ClaudeJson => config::LAUNCH_JSON,
        };
        let selected = Root::pin_local_file(root, &RelPath::parse(relative).ok()?).ok()?;
        let deny_writes = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(root.join(relative))
            .ok()?;
        if selected.identity().ok()? != navak_win::file_rename::file_identity(&deny_writes).ok()? {
            return None;
        }
        let preferred = match source {
            Source::NavakToml => None,
            Source::ClaudeJson => Some((
                Root::new(root).ok()?,
                RelPath::parse(config::LAUNCH_TOML).ok()?,
            )),
        };
        let pinned = Self {
            selected,
            _deny_writes: deny_writes,
            preferred,
        };
        pinned.current().then_some(pinned)
    }
    // Keep the verified leaf and all ancestors stable until the synchronous handoff.
    // For Claude JSON, also sample the higher-priority name at the handoff.
    pub(super) fn current(&self) -> bool {
        self.selected.check_plain().is_ok()
            && self.preferred.as_ref().is_none_or(|(root, path)| {
                matches!(
                    root.open_local_file(path),
                    Err(navak_files::Error::NotFound)
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_reviewed_json_launch_keeps_its_source_target_and_project_masks_at_handoff() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir(root.join(".claude")).unwrap();
        let path = root.join(config::LAUNCH_JSON);
        let write = |program: &str, other: &str| {
            let json = serde_json::json!({"configurations":[
                {"name":"chosen","runtimeExecutable":program,"port":30827},
                {"name":"other","runtimeExecutable":"other.exe","env":{"API_TOKEN":other}}
            ]});
            std::fs::write(&path, json.to_string()).unwrap();
        };
        write("fixture.exe", "initial-test-secret");
        let file = config::load(root).unwrap().unwrap();
        let target =
            crate::preview_config::review::launch_target(root, file.source, &file.servers[0])
                .unwrap();
        let live = crate::secrets::Masking::detached().live().unwrap();
        let rules = crate::tool_rules::ToolRules::in_memory();
        let read = Read::new(
            root.to_owned(),
            live.clone(),
            live.known().generation(),
            (rules.clone(), rules.checked_policy().unwrap().0),
            target,
        )
        .unwrap();
        let result = read
            .fit(&navak_browser_tools::wrap_page_data(
                "public fixture label",
                40960,
            ))
            .unwrap();
        let pinned = read.checked_file(&result).unwrap();
        assert!(pinned.current());
        assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
        std::fs::create_dir(root.join(".navak")).unwrap();
        let preferred = root.join(config::LAUNCH_TOML);
        std::fs::write(
            &preferred,
            "[[server]]\nname='chosen'\ncommand='fixture.exe'\nport=30827\n",
        )
        .unwrap();
        assert!(!pinned.current());
        assert!(read.checked_file(&result).is_none());
        drop(pinned);
        std::fs::remove_file(preferred).unwrap();
        write("fixture.exe", "public fixture label");
        assert!(read.checked_file(&result).is_none());
        write("different.exe", "initial-test-secret");
        assert!(read.checked_file(&result).is_none());
    }

    #[tokio::test]
    async fn a_late_owner_mask_or_rule_revision_closes_the_final_transfer() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".navak")).unwrap();
        std::fs::write(temp.path().join(navak_preview::config::LAUNCH_TOML),"[[server]]\nname='fixture'\ncommand='fixture.exe'\nport=30827\nenv={API_TOKEN='project-fixture-only'}\n").unwrap();
        let masks = crate::secrets::Masking::detached();
        let live = masks.live().unwrap();
        let rules = crate::tool_rules::ToolRules::in_memory();
        let file = config::load(temp.path()).unwrap().unwrap();
        let target = crate::preview_config::review::launch_target(
            temp.path(),
            file.source,
            &file.servers[0],
        )
        .unwrap();
        let begin = || {
            Read::new(
                temp.path().to_owned(),
                live.clone(),
                live.known().generation(),
                (rules.clone(), rules.checked_policy().unwrap().0),
                target,
            )
            .unwrap()
        };
        let read = begin();
        let data = navak_browser_tools::wrap_page_data("fixture public label", 40960);
        let value = read.fit(&data).unwrap();
        assert!(read.checked_file(&value).is_some());
        assert!(
            read.fit(&navak_browser_tools::wrap_page_data(
                "project-fixture-only",
                40960
            ))
            .is_err()
        );
        assert!(
            read.release::<()>(Instant::now() - Duration::from_secs(1), || panic!(
                "expired document"
            ))
            .is_none()
        );
        let _known = masks.known().scope("fixture public label").unwrap();
        assert!(
            read.release::<()>(Instant::now() + Duration::from_secs(1), || panic!(
                "mask changed"
            ))
            .is_none()
        );
        let later = begin();
        rules
            .save(
                "version=1\n[[rule]]\nid='deny-fixture'\naction='deny'\ntool='browser_snapshot'\n",
            )
            .await
            .unwrap();
        assert!(
            later
                .release::<()>(Instant::now() + Duration::from_secs(1), || panic!(
                    "owner policy changed"
                ))
                .is_none()
        );
    }
}
