//! Downloading a skill folder from GitHub at one commit, and the catalog search.
//!
//! Three requests, all read with a byte limit: the commit of the default branch
//! (`GET /repos/{repo}/commits/HEAD` with the `sha` media type, only when no commit is
//! given), the whole tree of the commit (`GET /repos/{repo}/git/trees/{commit}?recursive=1`,
//! sizes and kinds of every entry, so limits are checked before any file is read), then
//! each file of the skill folder from the raw host at the same commit. No archive is
//! unpacked and nothing downloaded is run; every path is checked again by
//! [`navak_skills::install`] before it touches the disk.
//!
//! The network client is made on first use, so an engine that never opens the skills
//! screen holds no TLS state.

use std::future::Future;
use std::sync::{Once, OnceLock};
use std::time::Duration;

use navak_skills::catalog::{
    CatalogLimits, CatalogResponse, CommitId, FetchedEntry, FetchedKind, FetchedSkill,
    SkillFetcher, SkillSourceRef, SkillsShCatalog,
};
use navak_skills::install::InstallLimits;
use navak_skills::skill::SKILL_MD;
use navak_skills::{Error, Result};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_LENGTH};
use serde::Deserialize;

use super::{BoxFuture, SkillRemote};

/// GitHub's API.
pub(crate) const DEFAULT_API_URL: &str = "https://api.github.com";
/// Where GitHub serves file contents.
pub(crate) const DEFAULT_RAW_URL: &str = "https://raw.githubusercontent.com";
/// Largest tree answer read: a repository with tens of thousands of files.
const MAX_TREE_BYTES: usize = 8 * 1024 * 1024;
/// Largest answer for the commit of the default branch.
const MAX_SHA_BYTES: usize = 256;
/// Whole-request time limit.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// What a tree entry is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TreeKind {
    /// A file of this size.
    Blob(u64),
    /// A folder.
    Tree,
    /// A symbolic link (mode `120000`).
    Link,
    /// Another repository (mode `160000`).
    Submodule,
}

/// One entry of a repository tree, its path from the repository root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TreeEntry {
    pub(crate) path: String,
    pub(crate) kind: TreeKind,
}

/// One file or folder to fetch, its path relative to the skill folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Planned {
    /// Read `repo_path` (`size` bytes) and store it as `rel`.
    File {
        rel: String,
        repo_path: String,
        size: u64,
    },
    /// A folder.
    Dir { rel: String },
    /// A link or another repository; the install step refuses it.
    Link { rel: String },
}

#[derive(Deserialize)]
struct RawTree {
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    tree: Vec<RawEntry>,
}

#[derive(Deserialize)]
struct RawEntry {
    path: String,
    #[serde(default)]
    mode: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    size: Option<u64>,
}

/// Reads a `git/trees` answer.
///
/// # Errors
/// [`Error::Catalog`] for an answer that is not the expected JSON, [`Error::Limit`] when
/// GitHub cut the tree short.
pub(crate) fn parse_tree(body: &[u8]) -> Result<Vec<TreeEntry>> {
    let raw: RawTree = serde_json::from_slice(body)
        .map_err(|e| Error::Catalog(format!("bad tree answer: {e}")))?;
    if raw.truncated {
        return Err(Error::Limit(
            "the repository is too large to list; name a smaller one".into(),
        ));
    }
    let mut out = Vec::with_capacity(raw.tree.len());
    for e in raw.tree {
        let kind = match (e.kind.as_str(), e.mode.as_str()) {
            (_, "120000") => TreeKind::Link,
            ("commit", _) | (_, "160000") => TreeKind::Submodule,
            ("tree", _) => TreeKind::Tree,
            ("blob", _) => TreeKind::Blob(e.size.unwrap_or(0)),
            _ => continue,
        };
        out.push(TreeEntry { path: e.path, kind });
    }
    Ok(out)
}

/// The folders whose last part is `skill` and that hold a `SKILL.md`.
pub(crate) fn find_skill_folders(tree: &[TreeEntry], skill: &str) -> Vec<String> {
    let suffix = format!("/{SKILL_MD}");
    let mut out: Vec<String> = tree
        .iter()
        .filter(|e| matches!(e.kind, TreeKind::Blob(_)))
        .filter_map(|e| e.path.strip_suffix(&suffix))
        .filter(|folder| folder.rsplit('/').next() == Some(skill))
        .map(str::to_owned)
        .collect();
    out.sort();
    out
}

/// The entries under `folder`, with the install limits checked on the sizes the tree
/// gives, before anything is downloaded.
///
/// # Errors
/// [`Error::Limit`] past `limits`, [`Error::MissingSkillMd`] when the folder has no
/// `SKILL.md` (or does not exist).
pub(crate) fn plan(
    tree: &[TreeEntry],
    folder: &str,
    limits: &InstallLimits,
) -> Result<Vec<Planned>> {
    let prefix = format!("{folder}/");
    let mut out = Vec::new();
    let mut total: u64 = 0;
    let mut has_skill_md = false;
    for e in tree {
        let Some(rel) = e.path.strip_prefix(&prefix) else {
            continue;
        };
        if rel.is_empty() {
            continue;
        }
        // Checked before the path becomes part of a download address; the install step
        // checks it again before it touches the disk.
        navak_skills::paths::check_relative_path(rel)?;
        if out.len() >= limits.max_files {
            return Err(Error::Limit(format!(
                "more than {} entries in the skill folder",
                limits.max_files
            )));
        }
        let rel = rel.to_owned();
        out.push(match e.kind {
            TreeKind::Blob(size) => {
                if size > limits.max_file_bytes {
                    return Err(Error::Limit(format!("{rel} is too large")));
                }
                total = total.saturating_add(size);
                if total > limits.max_total_bytes {
                    return Err(Error::Limit("the skill is too large".into()));
                }
                has_skill_md |= rel == SKILL_MD;
                Planned::File {
                    rel,
                    repo_path: e.path.clone(),
                    size,
                }
            }
            TreeKind::Tree => Planned::Dir { rel },
            TreeKind::Link | TreeKind::Submodule => Planned::Link { rel },
        });
    }
    if !has_skill_md {
        return Err(Error::MissingSkillMd(folder.into()));
    }
    Ok(out)
}

/// `base` with `segments` appended, each percent-encoded as one path segment.
fn with_segments<'a>(
    base: &reqwest::Url,
    segments: impl IntoIterator<Item = &'a str>,
) -> Result<reqwest::Url> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|()| Error::Catalog("address cannot be used as a base".into()))?
        .pop_if_empty()
        .extend(segments);
    Ok(url)
}

/// Plain HTTP is accepted only for the machine itself (a test server).
fn checked_base(address: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(address).map_err(|e| Error::Catalog(e.to_string()))?;
    let local = match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    };
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        other => return Err(Error::Catalog(format!("scheme {other:?} not allowed"))),
    }
    if url.cannot_be_a_base() || !url.username().is_empty() || url.password().is_some() {
        return Err(Error::Catalog("address cannot be used as a base".into()));
    }
    Ok(url)
}

fn is_https(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
}

/// rustls needs a process-wide crypto provider; one installed elsewhere stays.
fn ensure_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Reads skill folders from GitHub.
#[derive(Debug, Clone)]
pub(crate) struct GithubFetcher {
    known: navak_redact::SharedKnown,
    client: reqwest::Client,
    api: reqwest::Url,
    raw: reqwest::Url,
    limits: InstallLimits,
}

impl GithubFetcher {
    /// A fetcher for `api` and `raw` (HTTPS, or HTTP on this machine only).
    ///
    /// # Errors
    /// [`Error::Catalog`] for an unusable address or client.
    pub(crate) fn new(
        api: &str,
        raw: &str,
        limits: InstallLimits,
        known: navak_redact::SharedKnown,
    ) -> Result<Self> {
        ensure_crypto_provider();
        let api = checked_base(api)?;
        let raw = checked_base(raw)?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(REQUEST_TIMEOUT)
            .https_only(is_https(&api) && is_https(&raw))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(concat!("Navak/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| Error::Catalog(e.to_string()))?;
        Ok(Self {
            known,
            client,
            api,
            raw,
            limits,
        })
    }

    async fn get(&self, url: reqwest::Url, accept: &str, limit: usize) -> Result<Vec<u8>> {
        if self.known.current().matches(url.as_str()) {
            return Err(Error::Catalog(
                "the skill address cannot be shown safely".into(),
            ));
        }
        let mut response = self
            .client
            .get(url)
            .header(ACCEPT, accept)
            .send()
            .await
            .map_err(|e| Error::Network(e.without_url().to_string()))?;
        if response.status() != StatusCode::OK {
            return Err(Error::Status(response.status().as_u16()));
        }
        let announced = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if announced.is_some_and(|n| n > limit as u64) {
            return Err(Error::Limit("answer too large".into()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| Error::Network(e.without_url().to_string()))?
        {
            if body.len().saturating_add(chunk.len()) > limit {
                return Err(Error::Limit("answer too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    fn repo_parts(repo: &str) -> Result<(&str, &str)> {
        if !navak_skills::catalog::is_repo(repo) {
            return Err(Error::Catalog(format!("not a repository: {repo:?}")));
        }
        repo.split_once('/')
            .ok_or_else(|| Error::Catalog(format!("not a repository: {repo:?}")))
    }

    /// The commit the default branch points at now.
    pub(crate) async fn head_commit(&self, repo: &str) -> Result<CommitId> {
        let (owner, name) = Self::repo_parts(repo)?;
        let url = with_segments(&self.api, ["repos", owner, name, "commits", "HEAD"])?;
        let body = self
            .get(url, "application/vnd.github.sha", MAX_SHA_BYTES)
            .await?;
        let text =
            String::from_utf8(body).map_err(|_| Error::Catalog("commit id is not text".into()))?;
        CommitId::parse(&text)
    }

    /// Every entry of the repository at `commit`.
    pub(crate) async fn tree(&self, repo: &str, commit: &CommitId) -> Result<Vec<TreeEntry>> {
        let (owner, name) = Self::repo_parts(repo)?;
        let mut url = with_segments(
            &self.api,
            ["repos", owner, name, "git", "trees", commit.as_str()],
        )?;
        url.query_pairs_mut().clear().append_pair("recursive", "1");
        let body = self
            .get(url, "application/vnd.github+json", MAX_TREE_BYTES)
            .await?;
        parse_tree(&body)
    }

    async fn fetch_impl(&self, source: &SkillSourceRef, commit: &CommitId) -> Result<FetchedSkill> {
        let tree = self.tree(&source.repo, commit).await?;
        let planned = plan(&tree, &source.path, &self.limits)?;
        let (owner, name) = Self::repo_parts(&source.repo)?;
        let mut entries = Vec::with_capacity(planned.len());
        for p in planned {
            entries.push(match p {
                Planned::Dir { rel } => FetchedEntry {
                    path: rel,
                    kind: FetchedKind::Dir,
                },
                Planned::Link { rel } => FetchedEntry {
                    path: rel,
                    kind: FetchedKind::Symlink(String::new()),
                },
                Planned::File {
                    rel,
                    repo_path,
                    size,
                } => {
                    if self.known.current().matches(&repo_path) {
                        return Err(Error::Catalog(
                            "the skill path cannot be shown safely".into(),
                        ));
                    }
                    let segments = [owner, name, commit.as_str()]
                        .into_iter()
                        .chain(repo_path.split('/'));
                    let url = with_segments(&self.raw, segments)?;
                    let limit = usize::try_from(size).unwrap_or(usize::MAX);
                    let bytes = self.get(url, "*/*", limit).await?;
                    if bytes.len() as u64 != size {
                        return Err(Error::Catalog(format!(
                            "{rel}: got {} bytes, the tree says {size}",
                            bytes.len()
                        )));
                    }
                    FetchedEntry {
                        path: rel,
                        kind: FetchedKind::File(bytes),
                    }
                }
            });
        }
        Ok(FetchedSkill {
            commit: commit.clone(),
            entries,
        })
    }
}

impl SkillFetcher for GithubFetcher {
    fn fetch(
        &self,
        source: &SkillSourceRef,
        commit: &CommitId,
    ) -> impl Future<Output = Result<FetchedSkill>> + Send {
        self.fetch_impl(source, commit)
    }
}

/// The catalog and GitHub, each made on first use.
#[derive(Debug)]
pub(crate) struct NetRemote {
    known: navak_redact::SharedKnown,
    catalog_url: String,
    api_url: String,
    raw_url: String,
    limits: InstallLimits,
    catalog: OnceLock<SkillsShCatalog>,
    github: OnceLock<GithubFetcher>,
}

impl NetRemote {
    pub(crate) fn new(
        known: navak_redact::SharedKnown,
        catalog_url: String,
        api_url: String,
        raw_url: String,
        limits: InstallLimits,
    ) -> Self {
        Self {
            known,
            catalog_url,
            api_url,
            raw_url,
            limits,
            catalog: OnceLock::new(),
            github: OnceLock::new(),
        }
    }

    fn catalog(&self) -> Result<&SkillsShCatalog> {
        if let Some(c) = self.catalog.get() {
            return Ok(c);
        }
        let base = checked_base(&self.catalog_url)?;
        let limits = CatalogLimits {
            require_https: is_https(&base),
            ..CatalogLimits::default()
        };
        let made = SkillsShCatalog::new(&self.catalog_url, limits)?;
        Ok(self.catalog.get_or_init(|| made))
    }

    fn github(&self) -> Result<&GithubFetcher> {
        if let Some(g) = self.github.get() {
            return Ok(g);
        }
        let made = GithubFetcher::new(
            &self.api_url,
            &self.raw_url,
            self.limits,
            self.known.clone(),
        )?;
        Ok(self.github.get_or_init(|| made))
    }
}

impl SkillRemote for NetRemote {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, CatalogResponse> {
        Box::pin(async move { self.catalog()?.search_response(query).await })
    }

    fn resolve<'a>(
        &'a self,
        repo: &'a str,
        skill: Option<&'a str>,
        path: Option<&'a str>,
        commit: Option<CommitId>,
    ) -> BoxFuture<'a, (SkillSourceRef, CommitId)> {
        Box::pin(async move {
            let github = self.github()?;
            let commit = match commit {
                Some(c) => c,
                None => github.head_commit(repo).await?,
            };
            if let Some(path) = path {
                return Ok((SkillSourceRef::new(repo, path)?, commit));
            }
            let Some(skill) = skill else {
                return Err(Error::Catalog("name the skill or its folder".into()));
            };
            let tree = github.tree(repo, &commit).await?;
            let folders = find_skill_folders(&tree, skill);
            match folders.as_slice() {
                [one] => Ok((SkillSourceRef::new(repo, one)?, commit)),
                [] => Err(Error::Catalog(format!(
                    "no folder {skill:?} with a SKILL.md in {repo}; name its folder"
                ))),
                many => Err(Error::Catalog(format!(
                    "several folders named {skill:?} in {repo}: {}; name one",
                    many.join(", ")
                ))),
            }
        })
    }

    fn fetch<'a>(
        &'a self,
        source: &'a SkillSourceRef,
        commit: &'a CommitId,
    ) -> BoxFuture<'a, FetchedSkill> {
        Box::pin(async move { self.github()?.fetch(source, commit).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<TreeEntry> {
        parse_tree(
            br#"{"sha":"x","truncated":false,"tree":[
                {"path":"README.md","mode":"100644","type":"blob","size":5},
                {"path":"skills","mode":"040000","type":"tree"},
                {"path":"skills/pdf","mode":"040000","type":"tree"},
                {"path":"skills/pdf/SKILL.md","mode":"100644","type":"blob","size":40},
                {"path":"skills/pdf/scripts","mode":"040000","type":"tree"},
                {"path":"skills/pdf/scripts/run.py","mode":"100755","type":"blob","size":12},
                {"path":"skills/pdf/link","mode":"120000","type":"blob","size":7},
                {"path":"skills/pdf/vendor","mode":"160000","type":"commit"},
                {"path":"other/pdf/SKILL.md","mode":"100644","type":"blob","size":3},
                {"path":"skills/docx/SKILL.md","mode":"100644","type":"blob","size":3}
            ]}"#,
        )
        .unwrap()
    }

    #[test]
    fn a_tree_should_read_files_folders_links_and_submodules() {
        let t = tree();
        let kind = |p: &str| t.iter().find(|e| e.path == p).map(|e| e.kind.clone());

        assert_eq!(kind("skills/pdf/SKILL.md"), Some(TreeKind::Blob(40)));
        assert_eq!(kind("skills/pdf"), Some(TreeKind::Tree));
        assert_eq!(kind("skills/pdf/link"), Some(TreeKind::Link));
        assert_eq!(kind("skills/pdf/vendor"), Some(TreeKind::Submodule));
    }

    #[test]
    fn a_cut_tree_should_be_refused() {
        let err = parse_tree(br#"{"truncated":true,"tree":[]}"#).unwrap_err();

        assert!(matches!(err, Error::Limit(_)), "{err}");
    }

    #[test]
    fn a_skill_should_be_found_by_its_folder_name_and_every_match_named() {
        let t = tree();

        assert_eq!(find_skill_folders(&t, "docx"), ["skills/docx"]);
        assert_eq!(find_skill_folders(&t, "pdf"), ["other/pdf", "skills/pdf"]);
        assert!(find_skill_folders(&t, "pd").is_empty());
    }

    #[test]
    fn a_plan_should_keep_only_the_folder_and_mark_links() {
        let planned = plan(&tree(), "skills/pdf", &InstallLimits::default()).unwrap();

        assert_eq!(
            planned,
            [
                Planned::File {
                    rel: "SKILL.md".into(),
                    repo_path: "skills/pdf/SKILL.md".into(),
                    size: 40
                },
                Planned::Dir {
                    rel: "scripts".into()
                },
                Planned::File {
                    rel: "scripts/run.py".into(),
                    repo_path: "skills/pdf/scripts/run.py".into(),
                    size: 12
                },
                Planned::Link { rel: "link".into() },
                Planned::Link {
                    rel: "vendor".into()
                },
            ]
        );
    }

    #[test]
    fn a_plan_should_refuse_past_the_limits_before_any_download() {
        let small = InstallLimits {
            max_file_bytes: 20,
            ..InstallLimits::default()
        };
        let few = InstallLimits {
            max_files: 2,
            ..InstallLimits::default()
        };
        let tight = InstallLimits {
            max_total_bytes: 45,
            ..InstallLimits::default()
        };

        for limits in [small, few, tight] {
            let err = plan(&tree(), "skills/pdf", &limits).unwrap_err();
            assert!(matches!(err, Error::Limit(_)), "{err}");
        }
        assert!(matches!(
            plan(&tree(), "skills/none", &InstallLimits::default()),
            Err(Error::MissingSkillMd(_))
        ));
    }

    #[test]
    fn a_plan_should_refuse_a_path_that_climbs_out_before_any_download() {
        let mut t = tree();
        t.push(TreeEntry {
            path: "skills/pdf/../../evil".into(),
            kind: TreeKind::Blob(1),
        });

        let err = plan(&t, "skills/pdf", &InstallLimits::default()).unwrap_err();

        assert!(matches!(err, Error::UnsafePath { .. }), "{err}");
    }

    #[test]
    fn addresses_should_be_https_unless_on_this_machine() {
        assert!(checked_base("https://api.github.com").is_ok());
        assert!(checked_base("http://127.0.0.1:8080/").is_ok());
        assert!(checked_base("http://localhost:8080/").is_ok());
        assert!(checked_base("http://[::1]:8080/").is_ok());
        assert!(checked_base("http://api.github.com").is_err());
        assert!(checked_base("file:///C:/x").is_err());
        assert!(checked_base("https://user:pw@api.github.com").is_err());
    }

    #[test]
    fn a_file_address_should_encode_each_part_and_never_climb() {
        let raw = checked_base(DEFAULT_RAW_URL).unwrap();
        let url = with_segments(&raw, ["o", "r", "abc", "a b", "c%2Fd", "e/f"]).unwrap();

        assert_eq!(
            url.as_str(),
            "https://raw.githubusercontent.com/o/r/abc/a%20b/c%252Fd/e%2Ff"
        );
    }
}
