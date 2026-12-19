//! Additional admission for a Telegram-confirmed push to one explicitly listed GitHub branch.

use std::fmt;
use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::Deserialize;

use super::github::{self, VerifiedOwner};
use super::{PinnedRef, PushDir, PushPin, SendSettings, Setting, git_output_in, sha256};

const MAX_CONFIG: usize = 32 * 1024;
const MAX_PIN: usize = 64 * 1024;

/// The immutable local commit, resolved source and one destination covered by approval.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OwnerBranch {
    pub(crate) repository: String,
    pub(crate) branch: String,
    pub(crate) commit: String,
    source: String,
}

impl fmt::Debug for OwnerBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnerBranch").finish_non_exhaustive()
    }
}

impl OwnerBranch {
    fn from_pin(pin: &PushPin) -> Option<Self> {
        let (repository, branch, reference) = shape(pin)?;
        let source = pin.owner_source.as_deref()?;
        source_matches(reference, source).then(|| Self {
            repository: repository.to_ascii_lowercase(),
            branch: branch.to_owned(),
            commit: reference.object.clone(),
            source: source.to_owned(),
        })
    }

    /// The ordinary push check returned this pin after re-reading the local refs and objects.
    pub(crate) fn matches_pin(&self, fresh: &PushPin) -> bool {
        Self::from_pin(fresh).as_ref() == Some(self)
    }

    /// Append these settings to both the push and its ls-remote after the local check.
    pub(crate) fn transport_settings(&self, fresh: &PushPin) -> Option<Vec<Setting>> {
        let [url] = fresh.urls.as_slice() else {
            return None;
        };
        if !self.matches_pin(fresh) || url.full != url.shown {
            return None;
        }
        Some(vec![
            (format!("http.{}.followRedirects", url.full), "false".into()),
            (format!("http.{}.sslVerify", url.full), "true".into()),
        ])
    }

    /// In the engine's bare push folder, prove the proposed commit descends from the
    /// observed tip. The exact lease makes the server update that existing tip only.
    pub(in crate::outbox_exec) fn push_args(
        &self,
        fresh: &PushPin,
        tip: &str,
        dir: &PushDir,
        settings: &SendSettings,
        deadline: Instant,
        hardening: &[Setting],
    ) -> Option<Vec<String>> {
        if !self.matches_pin(fresh) || !self.accepts_tip(tip) {
            return None;
        }
        let [url] = fresh.urls.as_slice() else {
            return None;
        };
        if url.full != url.shown {
            return None;
        }
        let env = dir.env();
        let git =
            |args: &[&str]| git_output_in(args, dir.path(), settings, deadline, hardening, &env);
        let (status, kind) = git(&["--no-replace-objects", "cat-file", "-t", tip])?;
        if status != 0 || kind.trim_end() != "commit" {
            return None;
        }
        // Read parent links from the actual commit objects, including those reached
        // via alternates, independently of any repository-supplied commit graph.
        let (status, _) = git(&[
            "--no-replace-objects",
            "-c",
            "core.commitGraph=false",
            "merge-base",
            "--is-ancestor",
            tip,
            &self.commit,
        ])?;
        if status != 0 {
            return None;
        }
        let mut args = fresh.args();
        args.insert(
            1,
            format!("--force-with-lease=refs/heads/{}:{tip}", self.branch),
        );
        Some(args)
    }

    fn accepts_tip(&self, tip: &str) -> bool {
        tip.len() == self.commit.len() && github::valid_oid(tip)
    }
}

// The hash covers the original bytes. A display address with stripped user info must
// never stand in for the address that Git will actually receive.
fn shape(pin: &PushPin) -> Option<(&str, &str, &PinnedRef)> {
    let [url] = pin.urls.as_slice() else {
        return None;
    };
    let [reference] = pin.refs.as_slice() else {
        return None;
    };
    let path = url.shown.strip_prefix("https://github.com/")?;
    let repository = path.strip_suffix(".git").unwrap_or(path);
    let branch = reference.dest.strip_prefix("refs/heads/")?;
    let hash_len = match pin.object_format.as_str() {
        "sha1" => 40,
        "sha256" => 64,
        _ => return None,
    };
    let ordinary_remote = if pin.named {
        !pin.remote.is_empty()
            && !pin.remote.starts_with('-')
            && pin
                .remote
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._/".contains(&c))
    } else {
        pin.remote == url.shown
    };
    if pin.repo.is_empty()
        || !ordinary_remote
        || sha256(&url.shown) != url.hash
        || !navak_skills::catalog::is_repo(repository)
        || repository.ends_with(".git")
        || !github::valid_branch(branch)
        || reference.force
        || reference.lease.is_some()
        || !pin.options.is_empty()
        || reference.object.len() != hash_len
        || !github::valid_oid(&reference.object)
    {
        return None;
    }
    Some((repository, branch, reference))
}

fn source_matches(reference: &PinnedRef, proof: &str) -> bool {
    if reference.source == reference.object {
        return proof == reference.object;
    }
    if matches!(reference.source.len(), 40 | 64)
        && reference.source.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return false;
    }
    let Some(branch) = proof.strip_prefix("refs/heads/") else {
        return false;
    };
    github::valid_branch(branch)
        && (reference.source == "HEAD"
            || reference.source == proof
            || reference.source == branch && !branch.starts_with("refs/"))
}

/// Capture the same proof when holding an entry and immediately before sending it.
/// Both the symbolic source and the actual object must come from the engine's read folder.
pub(super) fn resolve_source(
    pin: &PushPin,
    git: &dyn Fn(&[&str]) -> Option<String>,
) -> Option<String> {
    let (_, _, reference) = shape(pin)?;
    let proof = if reference.source == reference.object {
        reference.object.clone()
    } else {
        // Exclude revision expressions, tags, flags and caller-supplied refspecs before
        // asking Git. A short branch name must resolve to that exact local branch.
        let short = reference
            .source
            .strip_prefix("refs/heads/")
            .unwrap_or(&reference.source);
        if reference.source != "HEAD"
            && (!github::valid_branch(short) || short.starts_with("refs/"))
        {
            return None;
        }
        let resolved = git(&[
            "rev-parse",
            "--verify",
            "-q",
            "--symbolic-full-name",
            &reference.source,
        ])?;
        if !source_matches(reference, &resolved)
            || git(&["rev-parse", "--verify", "-q", &resolved]).as_ref() != Some(&reference.object)
        {
            return None;
        }
        resolved
    };
    // The read folder also contains refs/replace. Inspect the actual object the bare
    // push will send, independently of a local replacement for that object.
    (git(&["--no-replace-objects", "cat-file", "-t", &reference.object]).as_deref()
        == Some("commit"))
    .then_some(proof)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BranchFile {
    branch: Vec<Grant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    repository: String,
    name: String,
}

fn allowed(path: &Path, target: &OwnerBranch) -> Option<()> {
    if !path.is_absolute() {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_CONFIG as u64 {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0
            || navak_win::file_links::link_count(&file).ok()? != 1
        {
            return None;
        }
    }
    let mut text = String::new();
    if file
        .take(MAX_CONFIG as u64 + 1)
        .read_to_string(&mut text)
        .ok()?
        > MAX_CONFIG
    {
        return None;
    }
    let config: BranchFile = toml::from_str(&text).ok()?;
    let mut found = false;
    for pair in config.branch {
        if !navak_skills::catalog::is_repo(&pair.repository) || !github::valid_branch(&pair.name) {
            return None;
        }
        found |=
            pair.repository.eq_ignore_ascii_case(&target.repository) && pair.name == target.branch;
    }
    found.then_some(())
}

// A newer pin format could include another destination or send option. The desktop
// reader accepts additional fields, but a remote approval only covers these fields.
fn understood_pin(raw: &str) -> Option<PushPin> {
    if raw.len() > MAX_PIN {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let known = |value: &serde_json::Value, names: &[&str]| {
        value
            .as_object()
            .is_some_and(|obj| obj.keys().all(|k| names.contains(&k.as_str())))
    };
    let [url] = value.get("urls")?.as_array()?.as_slice() else {
        return None;
    };
    let [reference] = value.get("refs")?.as_array()?.as_slice() else {
        return None;
    };
    if !known(
        &value,
        &[
            "repo",
            "remote",
            "named",
            "object_format",
            "urls",
            "refs",
            "options",
            "upstream",
            "owner_source",
        ],
    ) || !known(url, &["shown", "hash"])
        || !known(reference, &["source", "object", "dest", "force", "lease"])
    {
        return None;
    }
    // Read the original bytes so Serde still rejects duplicated fields.
    PushPin::from_text(raw)
}

#[cfg(test)]
type FakeVerifier =
    std::sync::Arc<dyn Fn(&OwnerBranch) -> Option<(VerifiedOwner, Option<String>)> + Send + Sync>;

/// Local grants are read on every call. The GitHub credential can be obtained only
/// by the engine-selected CLI, independently of any project or sender environment.
#[derive(Clone)]
pub(crate) struct OwnerPush {
    config: PathBuf,
    runtime: PathBuf,
    #[cfg(test)]
    fake: Option<FakeVerifier>,
}

impl fmt::Debug for OwnerPush {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnerPush").finish_non_exhaustive()
    }
}

impl OwnerPush {
    pub(crate) fn new(config_dir: &Path, runtime_dir: &Path) -> Self {
        Self {
            config: config_dir.join("telegram-branches.toml"),
            runtime: runtime_dir.to_owned(),
            #[cfg(test)]
            fake: None,
        }
    }

    pub(crate) fn candidate(&self, raw_pin: &str) -> Option<OwnerBranch> {
        let target = OwnerBranch::from_pin(&understood_pin(raw_pin)?)?;
        allowed(&self.config, &target)?;
        Some(target)
    }

    pub(crate) async fn verify_pin(
        &self,
        raw_pin: &str,
        expected: Option<VerifiedOwner>,
    ) -> Option<(OwnerBranch, VerifiedOwner)> {
        let (target, owner, _) = self.checked(raw_pin, expected).await?;
        Some((target, owner))
    }

    /// Read the *current* tip. The card binds the IDs, destination and proposed commit;
    /// the current tip protects the ensuing Git update against deletion or movement.
    pub(crate) async fn verify_dispatch(
        &self,
        raw_pin: &str,
        expected: VerifiedOwner,
    ) -> Option<(OwnerBranch, VerifiedOwner, String)> {
        let (target, owner, tip) = self.checked(raw_pin, Some(expected)).await?;
        let tip = tip.filter(|oid| target.accepts_tip(oid))?;
        Some((target, owner, tip))
    }

    async fn checked(
        &self,
        raw_pin: &str,
        expected: Option<VerifiedOwner>,
    ) -> Option<(OwnerBranch, VerifiedOwner, Option<String>)> {
        let target = self.candidate(raw_pin)?;
        let (observed, tip) = self.observe(&target, expected).await?;
        if observed.user_id == 0
            || observed.repository_id == 0
            || expected.is_some_and(|old| old != observed)
        {
            return None;
        }
        // A permission withdrawn while GitHub was answering wins.
        allowed(&self.config, &target)?;
        Some((target, observed, tip))
    }

    async fn observe(
        &self,
        target: &OwnerBranch,
        expected: Option<VerifiedOwner>,
    ) -> Option<(VerifiedOwner, Option<String>)> {
        #[cfg(test)]
        if let Some(fake) = &self.fake {
            return fake(target);
        }
        // Resolve only the machine-installed CLI. Reject links to another executable.
        let program_files = std::fs::canonicalize(navak_win::spawn::program_files()?).ok()?;
        let installed = program_files.join(r"GitHub CLI\gh.exe");
        let gh = std::fs::canonicalize(&installed).ok()?;
        if !gh.as_os_str().eq_ignore_ascii_case(installed.as_os_str()) {
            return None;
        }
        github::verify(
            &gh,
            &self.runtime,
            &target.repository,
            &target.branch,
            expected.map(|old| old.repository_id),
        )
        .await
        .ok()
        .map(|observation| (observation.owner, Some(observation.tip)))
    }

    #[cfg(test)]
    pub(crate) fn with_verifier(
        config_dir: &Path,
        runtime_dir: &Path,
        verify: impl Fn(&OwnerBranch) -> Option<VerifiedOwner> + Send + Sync + 'static,
    ) -> Self {
        Self::with_observer(config_dir, runtime_dir, move |target| {
            verify(target).map(|owner| (owner, None))
        })
    }

    #[cfg(test)]
    pub(crate) fn with_observer(
        config_dir: &Path,
        runtime_dir: &Path,
        observe: impl Fn(&OwnerBranch) -> Option<(VerifiedOwner, Option<String>)>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        let mut policy = Self::new(config_dir, runtime_dir);
        policy.fake = Some(std::sync::Arc::new(observe));
        policy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    const OBJECT: &str = "0123456789abcdef0123456789abcdef01234567";
    const REF: &str = "refs/heads/feature/x";
    const URL: &str = "https://github.com/Example/Tool.git";
    const GRANT: &str = "[[branch]]\nrepository = 'example/tool'\nname = 'feature/x'\n";
    const PROVEN: VerifiedOwner = VerifiedOwner {
        user_id: 17,
        repository_id: 91,
    };

    fn row() -> Value {
        json!({"repo":"C:/work/.git|1","remote":"origin","named":true,"object_format":"sha1",
               "urls":[{"shown":URL,"hash":sha256(URL)}],"refs":[{"source":"feature/x","object":OBJECT,
                 "dest":REF,"force":false,"lease":null}],"options":[],"owner_source":REF})
    }

    fn sandbox() -> (TempDir, OwnerPush) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("telegram-branches.toml"), GRANT).unwrap();
        let push = OwnerPush::with_verifier(dir.path(), dir.path(), |_| Some(PROVEN));
        (dir, push)
    }

    #[tokio::test]
    async fn listed_branch_accepts_one_proven_commit_and_rechecks_both_ids() {
        let (_dir, service) = sandbox();
        let mut raw = row();
        raw["upstream"] = json!(true);
        let (target, proof) = service
            .verify_pin(&raw.to_string(), Some(PROVEN))
            .await
            .unwrap();
        assert_eq!(proof, PROVEN);
        assert_eq!(
            (
                &target.repository[..],
                &target.branch[..],
                &target.commit[..]
            ),
            ("example/tool", "feature/x", OBJECT)
        );
        for old in [
            VerifiedOwner {
                user_id: 19,
                ..PROVEN
            },
            VerifiedOwner {
                repository_id: 19,
                ..PROVEN
            },
        ] {
            assert!(
                service
                    .verify_pin(&raw.to_string(), Some(old))
                    .await
                    .is_none()
            );
        }
        let mut fresh = PushPin::from_text(&raw.to_string()).unwrap();
        assert!(target.transport_settings(&fresh).is_none()); // fresh full URL comes only from Git.
        fresh.urls[0].full = URL.to_owned();
        assert_eq!(
            target.transport_settings(&fresh),
            Some(vec![
                (format!("http.{URL}.followRedirects"), "false".into()),
                (format!("http.{URL}.sslVerify"), "true".into())
            ])
        );
    }

    #[test]
    fn exact_url_hash_ref_source_and_object_are_required() {
        let (_dir, gate) = sandbox();
        let denied = |raw: &Value| assert!(gate.candidate(&raw.to_string()).is_none());
        for url in [
            "http://github.com/Example/Tool.git",
            "https://name@github.com/Example/Tool.git",
            "https://github.com:443/Example/Tool.git",
            "https://other/Example/Tool.git",
            "https://github.com/Example/Tool.git/more",
            "https://github.com/Example/Tool.git?query",
            "https://github.com/Example/Tool.git#part",
            "https://github.com/../Tool.git",
            "https://github.com/Example/%54ool.git",
        ] {
            let mut v = row();
            v["urls"][0] = json!({"shown":url,"hash":sha256(url)});
            denied(&v);
        }
        let mut v = row();
        v["urls"][0]["hash"] = json!(sha256("https://other"));
        denied(&v);
        let mut v = row();
        v["urls"][0]["full"] = json!("another url");
        denied(&v);
        let mut v = row();
        v["urls"]
            .as_array_mut()
            .unwrap()
            .push(row()["urls"][0].clone());
        denied(&v);
        let mut v = row();
        v["refs"]
            .as_array_mut()
            .unwrap()
            .push(row()["refs"][0].clone());
        denied(&v);
        for (field, value) in [
            ("force", json!(true)),
            ("lease", json!("")),
            ("source", json!("")),
            ("source", json!("refs/tags/release")),
            ("dest", json!("refs/tags/feature/x")),
            ("source", json!("other")),
            ("object", json!("deadbeef")),
            ("object", json!("0".repeat(40))),
        ] {
            let mut v = row();
            v["refs"][0][field] = value;
            denied(&v);
        }
        for option in ["--force", "--dry-run", "--atomic", "--push-option=x"] {
            let mut v = row();
            v["options"] = json!([option]);
            denied(&v);
        }
        let mut v = row();
        v["unknown_send_option"] = json!(true);
        denied(&v);
        let mut v = row();
        v["object_format"] = json!("sha256");
        denied(&v);
        v["refs"][0]["object"] = json!("a".repeat(64));
        assert!(gate.candidate(&v.to_string()).is_some());
    }

    #[test]
    fn legacy_pins_read_on_desktop_but_need_new_source_evidence_for_telegram() {
        let (_dir, gate) = sandbox();
        let mut raw = row();
        raw.as_object_mut().unwrap().remove("owner_source");
        let old = PushPin::from_text(&raw.to_string()).unwrap();
        assert!(old.owner_source.is_none());
        assert!(gate.candidate(&raw.to_string()).is_none());
        assert!(!old.to_text().contains("owner_source"));
    }

    #[test]
    fn local_proof_refuses_a_tag_noncommit_or_changed_head_even_when_the_oid_is_the_same() {
        let mut raw = row();
        raw["refs"][0]["source"] = json!("HEAD");
        let mut fresh = PushPin::from_text(&raw.to_string()).unwrap();
        let target = OwnerBranch::from_pin(&fresh).unwrap();
        let resolve = |pin: &PushPin, resolved: &str, kind: &str| {
            resolve_source(pin, &|args| match args {
                [
                    "rev-parse",
                    "--verify",
                    "-q",
                    "--symbolic-full-name",
                    "HEAD",
                ] => Some(resolved.to_owned()),
                ["rev-parse", "--verify", "-q", name] if *name == resolved => {
                    Some(OBJECT.to_owned())
                }
                ["--no-replace-objects", "cat-file", "-t", oid] if *oid == OBJECT => {
                    Some(kind.to_owned())
                }
                _ => None,
            })
        };
        assert_eq!(resolve(&fresh, REF, "commit").as_deref(), Some(REF));
        assert!(resolve(&fresh, "refs/tags/v1", "commit").is_none());
        assert!(resolve(&fresh, REF, "blob").is_none());
        fresh.owner_source = resolve(&fresh, "refs/heads/elsewhere", "commit");
        assert!(!target.matches_pin(&fresh));
    }

    #[test]
    fn missing_oversized_wildcard_or_incomplete_grants_never_match() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("telegram-branches.toml");
        let gate = OwnerPush::new(dir.path(), dir.path());
        let raw = row().to_string();
        assert!(gate.candidate(&raw).is_none());
        for config in [
            format!("{GRANT}#{}", "x".repeat(MAX_CONFIG)),
            GRANT.replace("feature/x", "feature/*"),
            GRANT.replace("feature/x", "Feature/x"),
            GRANT.replace("example/tool", "example/*"),
            GRANT.replace("name =", "other ="),
            format!("{GRANT}grant_all = true"),
        ] {
            std::fs::write(&path, config).unwrap();
            assert!(gate.candidate(&raw).is_none());
        }
        std::fs::write(&path, GRANT).unwrap();
        assert!(gate.candidate(&raw).is_some());
    }

    #[tokio::test]
    async fn revocation_during_the_remote_read_wins() {
        let (dir, _) = sandbox();
        let path = dir.path().join("telegram-branches.toml");
        let gate = OwnerPush::with_verifier(dir.path(), dir.path(), move |_| {
            std::fs::write(&path, "branch = []").unwrap();
            Some(PROVEN)
        });
        let raw = row().to_string();
        assert!(gate.candidate(&raw).is_some());
        assert!(gate.verify_pin(&raw, None).await.is_none());
        assert!(gate.candidate(&raw).is_none());
    }

    #[tokio::test]
    async fn dispatch_rechecks_the_owner_and_requires_a_current_tip_in_the_pinned_format() {
        const OTHER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let (_dir, mut gate) = sandbox();
        let raw = row().to_string();
        assert!(gate.verify_dispatch(&raw, PROVEN).await.is_none());
        for tip in [OBJECT.to_owned(), OTHER.to_owned(), "b".repeat(64)] {
            let response = tip.clone();
            gate.fake = Some(std::sync::Arc::new(move |_| {
                Some((PROVEN, Some(response.clone())))
            }));
            let result = gate.verify_dispatch(&raw, PROVEN).await;
            if tip.len() == 40 {
                let (target, observed, current) = result.unwrap();
                assert_eq!(target.commit, OBJECT);
                assert_eq!(observed, PROVEN);
                assert_eq!(current, tip);
            } else {
                assert!(result.is_none());
            }
            let replaced = VerifiedOwner {
                repository_id: 92,
                ..PROVEN
            };
            assert!(gate.verify_dispatch(&raw, replaced).await.is_none());
        }
    }

    #[test]
    fn push_requires_local_ancestry_and_an_existing_unchanged_remote_tip() {
        use std::time::Duration;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let global = root.join("empty.gitconfig");
        std::fs::write(&global, "").unwrap();
        let settings = SendSettings {
            timeout: Duration::from_secs(30),
            work_dir: root.join("engine"),
            env: vec![
                ("GIT_CONFIG_GLOBAL".into(), global.into_os_string()),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
                ("GIT_ALLOW_PROTOCOL".into(), "file".into()),
                ("GIT_AUTHOR_NAME".into(), "Fixture".into()),
                ("GIT_AUTHOR_EMAIL".into(), "fixture@example.invalid".into()),
                ("GIT_COMMITTER_NAME".into(), "Fixture".into()),
                (
                    "GIT_COMMITTER_EMAIL".into(),
                    "fixture@example.invalid".into(),
                ),
            ],
        };
        // Each independent Git operation gets the same bounded deadline as a fresh request.
        let deadline = || Instant::now() + settings.timeout;
        let ok = |cwd: &Path, args: &[&str]| {
            let (code, stdout) = git_output_in(args, cwd, &settings, deadline(), &[], &[]).unwrap();
            assert_eq!(code, 0, "{args:?}");
            stdout.trim_end().to_owned()
        };
        ok(
            root,
            &[
                "init",
                "--quiet",
                "--bare",
                "--template=",
                "--object-format=sha1",
                "remote.git",
            ],
        );
        let remote = root.join("remote.git");
        let tree = ok(&remote, &["mktree"]);
        let base = ok(&remote, &["commit-tree", &tree, "-m", "base"]);
        let proposed = ok(
            &remote,
            &["commit-tree", &tree, "-p", &base, "-m", "proposed"],
        );
        let sibling = ok(
            &remote,
            &["commit-tree", &tree, "-p", &base, "-m", "sibling"],
        );
        ok(&remote, &["update-ref", REF, &base]);

        // The engine reads the synthetic object store via alternates. The only transport
        // enabled in this fixture is a file remote pointing to the temporary bare repo.
        let dir = PushDir::make(
            &settings.work_dir,
            super::super::BARE_CONFIG,
            Some(remote.join("objects").display().to_string()),
        )
        .unwrap();
        ok(
            dir.path(),
            &["config", "remote.navak.url", remote.to_str().unwrap()],
        );
        let mut raw = row();
        raw["refs"][0]["object"] = json!(&proposed);
        let mut fresh = PushPin::from_text(&raw.to_string()).unwrap();
        fresh.urls[0].full = URL.to_owned();
        let branch = OwnerBranch::from_pin(&fresh).unwrap();
        let args_for = |tip: &str| {
            let until = deadline();
            let args = branch.push_args(&fresh, tip, &dir, &settings, until, &[]);
            assert!(
                Instant::now() < until,
                "ancestry check exceeded its deadline"
            );
            args
        };
        assert!(args_for(&sibling).is_none()); // a rewind across two siblings
        assert!(args_for(&"f".repeat(40)).is_none()); // no such local object
        let shallow = dir.path().join("shallow");
        std::fs::write(&shallow, format!("{proposed}\n")).unwrap();
        assert!(args_for(&base).is_none()); // both commits exist, their ancestry is unavailable
        std::fs::remove_file(shallow).unwrap();

        let args = args_for(&base).unwrap();
        assert_eq!(args[1], format!("--force-with-lease={REF}:{base}"));
        assert_eq!(args.last().unwrap(), &format!("{proposed}:{REF}"));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let send = || {
            git_output_in(&refs, dir.path(), &settings, deadline(), &[], &dir.env())
                .unwrap()
                .0
        };
        assert_eq!(send(), 0);
        assert_eq!(ok(&remote, &["rev-parse", REF]), proposed);

        // The same approved arguments cannot recreate a deleted branch.
        ok(&remote, &["update-ref", "-d", REF]);
        assert_ne!(send(), 0);
        let (status, _) = git_output_in(
            &["show-ref", "--verify", "--quiet", REF],
            &remote,
            &settings,
            deadline(),
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(status, 1);

        // A different tip appearing after the API read also survives unchanged.
        ok(&remote, &["update-ref", REF, &sibling]);
        assert_ne!(send(), 0);
        assert_eq!(ok(&remote, &["rev-parse", REF]), sibling);
    }
}
