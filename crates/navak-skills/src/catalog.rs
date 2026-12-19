//! Searching a skill catalog and fetching a skill folder at a fixed commit.
//!
//! [`CatalogSource`] is a search by text; [`SkillsShCatalog`] implements it over HTTP with
//! the `GET <base>/api/search?q=<query>` call the `skills` CLI uses. That call is not
//! documented, so it sits behind the trait and the base address is a parameter.
//! [`SkillFetcher`] downloads the files of one skill folder at one commit; the install
//! step ([`crate::install`]) checks every path it returns.

use std::future::Future;
use std::sync::Once;
use std::time::Duration;

use navak_redact::{KnownSecrets, Lang};
use reqwest::StatusCode;
use reqwest::header::CONTENT_LENGTH;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The public catalog.
pub const DEFAULT_CATALOG_URL: &str = "https://skills.sh";
/// Longest search text sent.
pub const MAX_QUERY_CHARS: usize = 200;
/// Longest text kept from a catalog field.
pub const MAX_FIELD_CHARS: usize = 200;

/// One search result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    /// Catalog id, `owner/repo/skill`.
    pub id: String,
    /// The repository, `owner/repo`.
    pub source: String,
    /// The skill's id within the repository.
    pub skill_id: String,
    /// Display name.
    pub name: String,
    /// Installs counted by the catalog.
    pub installs: u64,
}

/// A catalog that can be searched.
pub trait CatalogSource {
    /// Searches by text.
    fn search(&self, query: &str) -> impl Future<Output = Result<Vec<CatalogEntry>>> + Send;
}

/// Limits for catalog requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogLimits {
    /// Largest answer read.
    pub max_response_bytes: usize,
    /// Most results kept.
    pub max_entries: usize,
    /// Refuse plain HTTP (off only in tests against a local server).
    pub require_https: bool,
    /// Whole-request time limit.
    pub timeout: Duration,
}

impl Default for CatalogLimits {
    fn default() -> Self {
        Self {
            max_response_bytes: 1024 * 1024,
            max_entries: 100,
            require_https: true,
            timeout: Duration::from_secs(20),
        }
    }
}

/// The `skills.sh` search over HTTP.
#[derive(Debug, Clone)]
pub struct SkillsShCatalog {
    client: reqwest::Client,
    base: reqwest::Url,
    limits: CatalogLimits,
}

impl SkillsShCatalog {
    /// A catalog at `base_url` (for example [`DEFAULT_CATALOG_URL`]).
    ///
    /// # Errors
    /// [`Error::Catalog`] for an unusable address or client.
    pub fn new(base_url: &str, limits: CatalogLimits) -> Result<Self> {
        ensure_crypto_provider();
        let builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("Navak/", env!("CARGO_PKG_VERSION")));
        Self::with_client_builder(builder, base_url, limits)
    }

    /// A catalog with a client configured elsewhere (a proxy, no proxy in tests). The
    /// HTTPS rule and the time limit of `limits` are applied to it.
    ///
    /// # Errors
    /// [`Error::Catalog`] for an unusable address or client.
    pub fn with_client_builder(
        builder: reqwest::ClientBuilder,
        base_url: &str,
        limits: CatalogLimits,
    ) -> Result<Self> {
        ensure_crypto_provider();
        let base = reqwest::Url::parse(base_url).map_err(|e| Error::Catalog(e.to_string()))?;
        match base.scheme() {
            "https" => {}
            "http" if !limits.require_https => {}
            other => return Err(Error::Catalog(format!("scheme {other:?} not allowed"))),
        }
        if base.cannot_be_a_base() || !base.username().is_empty() || base.password().is_some() {
            return Err(Error::Catalog("address cannot be used as a base".into()));
        }
        let client = builder
            .https_only(limits.require_https)
            .timeout(limits.timeout)
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()
            .map_err(|e| Error::Catalog(e.to_string()))?;
        Ok(Self {
            client,
            base,
            limits,
        })
    }

    fn search_url(&self, query: &str) -> Result<reqwest::Url> {
        let mut url = self
            .base
            .join("api/search")
            .map_err(|e| Error::Catalog(e.to_string()))?;
        url.query_pairs_mut().clear().append_pair("q", query);
        Ok(url)
    }

    async fn fetch(&self, url: reqwest::Url) -> Result<Vec<u8>> {
        let limit = self.limits.max_response_bytes;
        let mut response = self
            .client
            .get(url)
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
            return Err(Error::Limit("catalog answer too large".into()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| Error::Network(e.without_url().to_string()))?
        {
            if body.len().saturating_add(chunk.len()) > limit {
                return Err(Error::Limit("catalog answer too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Fetch the bounded response with its original fields for policy checks before cleaning.
    ///
    /// # Errors
    /// A catalog, network or response size error.
    pub async fn search_response(&self, query: &str) -> Result<CatalogResponse> {
        let query = query
            .trim()
            .chars()
            .take(MAX_QUERY_CHARS)
            .collect::<String>();
        if query.is_empty() {
            return Ok(CatalogResponse {
                skills: Vec::new(),
                max_entries: self.limits.max_entries,
            });
        }
        let body = self.fetch(self.search_url(&query)?).await?;
        CatalogResponse::parse(&body, self.limits.max_entries)
    }
}

impl CatalogSource for SkillsShCatalog {
    async fn search(&self, query: &str) -> Result<Vec<CatalogEntry>> {
        Ok(self
            .search_response(query)
            .await?
            .entries(&KnownSecrets::default()))
    }
}

#[derive(Deserialize)]
struct RawResponse {
    #[serde(default)]
    skills: Vec<serde_json::Value>,
}

/// Parses a `skills.sh` search answer. Entries with a missing or malformed repository or
/// id are dropped; text fields are cleaned of control and invisible characters and cut to
/// [`MAX_FIELD_CHARS`].
///
/// # Errors
/// [`Error::Catalog`] when the answer is not the expected JSON.
pub fn parse_search_response(body: &[u8], max_entries: usize) -> Result<Vec<CatalogEntry>> {
    Ok(CatalogResponse::parse(body, max_entries)?.entries(&KnownSecrets::default()))
}

/// Original decoded catalog fields retained until the caller can apply its current masks.
pub struct CatalogResponse {
    skills: Vec<serde_json::Value>,
    max_entries: usize,
}

impl CatalogResponse {
    /// Decode the JSON response without transforming its identifiers or display names.
    ///
    /// # Errors
    /// [`Error::Catalog`] for an invalid response.
    pub fn parse(body: &[u8], max_entries: usize) -> Result<Self> {
        let value: serde_json::Value =
            serde_json::from_slice(body).map_err(|e| Error::Catalog(format!("bad answer: {e}")))?;
        if !value.is_object() {
            return Err(Error::Catalog("bad answer: not an object".into()));
        }
        let raw: RawResponse = serde_json::from_value(value)
            .map_err(|e| Error::Catalog(format!("bad answer: {e}")))?;
        Ok(Self {
            skills: raw.skills,
            max_entries,
        })
    }

    /// Omit identities containing protected values and mask display text before clipping it.
    pub fn entries(self, known: &KnownSecrets) -> Vec<CatalogEntry> {
        let mut out = Vec::new();
        for item in self.skills {
            if out.len() >= self.max_entries {
                break;
            }
            let raw = |k: &str| item.get(k).and_then(|v| v.as_str());
            let identity = |value: &str| clean_field(value, known, true);
            let (Some(id), Some(source)) = (
                raw("id").and_then(identity),
                raw("source").and_then(identity),
            ) else {
                continue;
            };
            if !is_repo(&source) {
                continue;
            }
            let skill_id = match raw("skillId") {
                Some(value) => match identity(value) {
                    Some(s) => s,
                    None => continue,
                },
                None => id.rsplit('/').next().unwrap_or_default().to_owned(),
            };
            if skill_id.is_empty() || crate::paths::check_relative_path(&skill_id).is_err() {
                continue;
            }
            let name = raw("name")
                .and_then(|s| clean_field(s, known, false))
                .unwrap_or_else(|| skill_id.clone());
            let installs = item.get("installs").and_then(|v| v.as_u64()).unwrap_or(0);
            out.push(CatalogEntry {
                id,
                source,
                skill_id,
                name,
                installs,
            });
        }
        out
    }
}

fn clean_field(raw: &str, known: &KnownSecrets, identity: bool) -> Option<String> {
    let visible = |c: &char| !c.is_control() && !crate::scan::is_hidden(*c);
    if known.is_empty() {
        return Some(
            raw.chars()
                .filter(visible)
                .take(MAX_FIELD_CHARS)
                .collect::<String>()
                .trim()
                .to_owned(),
        );
    }
    // Removing controls can join a protected value, and truncating can cut one in half.
    if identity && known.matches(raw) {
        return None;
    }
    let source = if identity {
        std::borrow::Cow::Borrowed(raw)
    } else {
        std::borrow::Cow::Owned(known.redact(raw, Lang::En).text)
    };
    let normalized: String = source.chars().filter(visible).collect();
    if identity && known.matches(&normalized) {
        return None;
    }
    let safe = if identity {
        normalized
    } else {
        known.redact(&normalized, Lang::En).text
    };
    Some(
        safe.chars()
            .take(MAX_FIELD_CHARS)
            .collect::<String>()
            .trim()
            .to_owned(),
    )
}

/// Whether `s` looks like a GitHub `owner/repo`.
pub fn is_repo(s: &str) -> bool {
    let mut parts = s.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let ok = |p: &str| {
        !p.is_empty()
            && p.len() <= 100
            && p != "."
            && p != ".."
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    ok(owner) && ok(repo)
}

/// Where a skill folder lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSourceRef {
    /// The repository, `owner/repo`.
    pub repo: String,
    /// The skill folder inside the repository, `/`-separated (for example `skills/pdf`).
    pub path: String,
}

impl SkillSourceRef {
    /// Checks both parts.
    ///
    /// # Errors
    /// [`Error::Catalog`] for a malformed repository, [`Error::UnsafePath`] for a path that
    /// could leave the repository.
    pub fn new(repo: &str, path: &str) -> Result<Self> {
        if !is_repo(repo) {
            return Err(Error::Catalog(format!("not a repository: {repo:?}")));
        }
        crate::paths::check_relative_path(path)?;
        Ok(Self {
            repo: repo.to_owned(),
            path: path.to_owned(),
        })
    }

    /// The last part of the path: the upstream folder name.
    pub fn folder(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// A full commit id: 40 (SHA-1) or 64 (SHA-256) lowercase hexadecimal digits.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CommitId(String);

impl CommitId {
    /// Parses a commit id; uppercase is accepted and lowered.
    ///
    /// # Errors
    /// [`Error::InvalidCommit`] for anything else, including abbreviated ids and branch
    /// names: an install is always pinned to one exact commit.
    pub fn parse(s: &str) -> Result<Self> {
        let lower = s.trim().to_ascii_lowercase();
        if (lower.len() == 40 || lower.len() == 64) && lower.chars().all(|c| c.is_ascii_hexdigit())
        {
            Ok(Self(lower))
        } else {
            Err(Error::InvalidCommit(s.to_owned()))
        }
    }

    /// The id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CommitId {
    type Error = Error;
    fn try_from(s: String) -> Result<Self> {
        Self::parse(&s)
    }
}

impl From<CommitId> for String {
    fn from(c: CommitId) -> Self {
        c.0
    }
}

/// One entry of a fetched folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchedKind {
    /// A file with its bytes.
    File(Vec<u8>),
    /// A folder (may be empty).
    Dir,
    /// A link and its target; always refused by the install step.
    Symlink(String),
}

/// One path of a fetched folder, relative to the skill folder, `/`-separated, as the
/// source gave it (not yet checked).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedEntry {
    /// The path.
    pub path: String,
    /// What it is.
    pub kind: FetchedKind,
}

/// A skill folder as downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedSkill {
    /// The commit the files are from.
    pub commit: CommitId,
    /// Every entry.
    pub entries: Vec<FetchedEntry>,
}

/// Downloads a skill folder at one commit.
pub trait SkillFetcher {
    /// Fetches the folder `source.path` of `source.repo` at `commit`.
    fn fetch(
        &self,
        source: &SkillSourceRef,
        commit: &CommitId,
    ) -> impl Future<Output = Result<FetchedSkill>> + Send;
}

/// rustls needs a process-wide crypto provider; `ring` builds with the MSVC toolchain
/// alone. If something else already installed one, that one stays.
fn ensure_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}
