//! Read-only GitHub evidence for an existing, owner-designated branch.

use std::future::Future;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use reqwest::header::{
    ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderMap, HeaderValue,
    LINK, LOCATION,
};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use tokio::io::AsyncReadExt;

const API: &str = "https://api.github.com";
const DEADLINE: Duration = Duration::from_secs(8);
const MAX_BODY: usize = 256 * 1024;
const MAX_TOKEN: usize = 4096;

/// Numeric evidence to bind at approval and compare again immediately before dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VerifiedOwner {
    pub(crate) user_id: u64,
    pub(crate) repository_id: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Observation {
    pub(super) owner: VerifiedOwner,
    pub(super) tip: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VerificationError {
    /// The designated target is invalid, changed, protected or belongs to another account.
    Refused,
    /// The evidence could not be obtained in full, including a missing branch.
    Indeterminate,
}

type Result<T> = std::result::Result<T, VerificationError>;
use VerificationError::{Indeterminate, Refused};

/// `gh` must be the absolute executable from an engine-trusted installation; `engine_cwd`
/// must be the engine's own directory. Neither comes from the repository or the proposal.
/// `repository` is the pinned github.com owner/name and `branch` the short destination name.
pub(super) async fn verify(
    gh: &Path,
    engine_cwd: &Path,
    repository: &str,
    branch: &str,
    expected_repository_id: Option<u64>,
) -> Result<Observation> {
    let target = Target::new(repository, branch)?;
    if !gh.is_absolute()
        || !engine_cwd.is_absolute()
        || !gh
            .file_name()
            .is_some_and(|f| f.eq_ignore_ascii_case("gh.exe"))
    {
        return Err(Indeterminate);
    }
    tokio::time::timeout(DEADLINE, async {
        let credential = credential_header(gh, engine_cwd).await?;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent(concat!("Navak/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| Indeterminate)?;
        target
            .inspect(expected_repository_id, |url| get(&client, &credential, url))
            .await
    })
    .await
    .map_err(|_| Indeterminate)?
}

// The credential exists only in a private pipe and a sensitive HTTP header. gh api follows
// redirects itself; the transport below can reject them before contacting another endpoint.
async fn credential_header(gh: &Path, cwd: &Path) -> Result<HeaderValue> {
    let mut cmd = tokio::process::Command::from(navak_win::spawn::command(gh));
    cmd.current_dir(cwd)
        .env_clear()
        .args(["auth", "token", "--hostname", "github.com", "--no-refresh"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // Windows profile and credential store only. Never inherit a session's GH_TOKEN,
    // GH_CONFIG_DIR, debug output, PATH tools, HTTP proxy or alternative GitHub host.
    for key in [
        "SystemRoot",
        "WINDIR",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env("GH_TELEMETRY", "0")
        .env("NO_COLOR", "1");
    let mut child = cmd.spawn().map_err(|_| Indeterminate)?;
    let stdout = child.stdout.take().ok_or(Indeterminate)?;
    let mut bytes = Vec::with_capacity(MAX_TOKEN + 8);
    bytes.extend_from_slice(b"Bearer ");
    let read = stdout
        .take(MAX_TOKEN as u64 + 1)
        .read_to_end(&mut bytes)
        .await;
    let secret = navak_win::Secret::new(bytes);
    let n = read.map_err(|_| Indeterminate)?;
    if n > MAX_TOKEN || !child.wait().await.map_err(|_| Indeterminate)?.success() {
        return Err(Indeterminate);
    }
    let line = secret
        .expose()
        .strip_suffix(b"\n")
        .unwrap_or(secret.expose());
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let token = &line[b"Bearer ".len()..];
    if token.is_empty() || !token.iter().all(|b| b.is_ascii_graphic()) {
        return Err(Indeterminate);
    }
    let mut header = HeaderValue::from_bytes(line).map_err(|_| Indeterminate)?;
    header.set_sensitive(true);
    Ok(header)
}

async fn get(client: &Client, credential: &HeaderValue, url: Url) -> Result<Vec<u8>> {
    let mut response = client
        .get(url)
        .header(AUTHORIZATION, credential.clone())
        .header(ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .send()
        .await
        .map_err(|_| Indeterminate)?;
    let length = response_length(response.status(), response.headers())?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Indeterminate)? {
        if bytes.len().saturating_add(chunk.len()) > MAX_BODY {
            return Err(Indeterminate);
        }
        bytes.extend_from_slice(&chunk);
    }
    if length.is_some_and(|n| n != bytes.len()) {
        return Err(Indeterminate);
    }
    Ok(bytes)
}

fn response_length(status: StatusCode, headers: &HeaderMap) -> Result<Option<usize>> {
    let media = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(str::trim);
    if status != StatusCode::OK
        || headers.contains_key(LOCATION)
        || headers.contains_key(LINK)
        || headers.contains_key(CONTENT_RANGE)
        || headers.get_all(CONTENT_TYPE).iter().count() != 1
        || headers.get_all(CONTENT_LENGTH).iter().count() > 1
        || !matches!(
            media,
            Some("application/json" | "application/vnd.github+json")
        )
    {
        return Err(Indeterminate);
    }
    let Some(header) = headers.get(CONTENT_LENGTH) else {
        return Ok(None);
    };
    let length = header
        .to_str()
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .ok_or(Indeterminate)?;
    if length > MAX_BODY {
        return Err(Indeterminate);
    }
    Ok(Some(length))
}

struct Target<'a> {
    repository: &'a str,
    owner: &'a str,
    name: &'a str,
    branch: &'a str,
}

impl<'a> Target<'a> {
    fn new(repository: &'a str, branch: &'a str) -> Result<Self> {
        if !navak_skills::catalog::is_repo(repository) || !valid_branch(branch) {
            return Err(Refused);
        }
        let (owner, name) = repository.split_once('/').ok_or(Refused)?;
        Ok(Self {
            repository,
            owner,
            name,
            branch,
        })
    }

    async fn inspect<F, Fut>(
        &self,
        expected_repository_id: Option<u64>,
        get: F,
    ) -> Result<Observation>
    where
        F: Fn(Url) -> Fut,
        Fut: Future<Output = Result<Vec<u8>>>,
    {
        let account: Account = decode(&get(endpoint(&["user"])?).await?)?;
        let repo_url = endpoint(&["repos", self.owner, self.name])?;
        let repo: Repository = decode(&get(repo_url).await?)?;
        if account.id == 0
            || repo.id == 0
            || repo.owner.id == 0
            || !valid_branch(&repo.default_branch)
        {
            return Err(Indeterminate);
        }
        if account.kind != "User"
            || repo.owner.kind != "User"
            || account.id != repo.owner.id
            || !account.login.eq_ignore_ascii_case(self.owner)
            || !repo.owner.login.eq_ignore_ascii_case(self.owner)
            || !repo.full_name.eq_ignore_ascii_case(self.repository)
            || expected_repository_id.is_some_and(|id| id != repo.id)
            || repo.default_branch == self.branch
        {
            return Err(Refused);
        }
        let branch_url = endpoint(&["repos", self.owner, self.name, "branches", self.branch])?;
        let branch: Branch = decode(&get(branch_url).await?)?;
        if branch.name != self.branch || branch.protected {
            return Err(Refused);
        }
        if !valid_oid(&branch.commit.sha) {
            return Err(Indeterminate);
        }

        let mut rules_url = endpoint(&[
            "repos",
            self.owner,
            self.name,
            "rules",
            "branches",
            self.branch,
        ])?;
        rules_url.set_query(Some("per_page=100&page=1"));
        let rules: Vec<serde::de::IgnoredAny> = decode(&get(rules_url).await?)?;
        if !rules.is_empty() {
            return Err(Refused);
        }
        Ok(Observation {
            owner: VerifiedOwner {
                user_id: account.id,
                repository_id: repo.id,
            },
            tip: branch.commit.sha,
        })
    }
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| Indeterminate)
}

pub(super) fn valid_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        && s.bytes().any(|c| c != b'0')
}

pub(super) fn valid_branch(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 1024
        && s != "@"
        && s != "HEAD"
        && !s.starts_with('-')
        && !s.ends_with('.')
        && !s.contains("..")
        && !s.contains("@{")
        && !s.chars().any(|c| c.is_control() || " ~^:?*[\\".contains(c))
        && s.split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

fn endpoint(segments: &[&str]) -> Result<Url> {
    let mut url = Url::parse(API).map_err(|_| Indeterminate)?;
    url.path_segments_mut()
        .map_err(|_| Indeterminate)?
        .extend(segments);
    Ok(url)
}

#[derive(Deserialize)]
struct Account {
    id: u64,
    login: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Repository {
    id: u64,
    full_name: String,
    default_branch: String,
    owner: Account,
}

#[derive(Deserialize)]
struct Branch {
    name: String,
    protected: bool,
    commit: BranchCommit,
}

#[derive(Deserialize)]
struct BranchCommit {
    sha: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::future::ready;

    const NAME: &str = "example/demo";
    const BRANCH: &str = "topic/part#2";
    const TIP: &str = "0123456789abcdef0123456789abcdef01234567";

    struct Fixture {
        user: Value,
        repo: Value,
        branch: Option<Value>,
        rules: Value,
    }

    impl Default for Fixture {
        fn default() -> Self {
            let user = json!({"id": 42, "login": "Example", "type": "User"});
            let repo = json!({"id": 71, "full_name": "Example/demo", "owner": user, "default_branch": "main"});
            Self {
                user,
                repo,
                branch: Some(json!({"name":BRANCH,"protected":false,"commit":{"sha":TIP}})),
                rules: json!([]),
            }
        }
    }

    impl Fixture {
        async fn inspect(&self, pinned: Option<u64>) -> Result<Observation> {
            Target::new(NAME, BRANCH)?
                .inspect(pinned, |url| {
                    assert_eq!(url.origin().ascii_serialization(), API);
                    // The slash and fragment delimiter in a short ref are data in one path segment.
                    let body = match (url.path(), url.query()) {
                        ("/user", None) => Some(&self.user),
                        ("/repos/example/demo", None) => Some(&self.repo),
                        ("/repos/example/demo/branches/topic%2Fpart%232", None) => {
                            self.branch.as_ref()
                        }
                        (
                            "/repos/example/demo/rules/branches/topic%2Fpart%232",
                            Some("per_page=100&page=1"),
                        ) => Some(&self.rules),
                        _ => None,
                    };
                    ready(
                        body.map(|value| value.to_string().into_bytes())
                            .ok_or(Indeterminate),
                    )
                })
                .await
        }
    }

    #[tokio::test]
    async fn verifies_the_existing_designated_ref_and_binds_numeric_ids() {
        let expected = Ok(Observation {
            owner: VerifiedOwner {
                user_id: 42,
                repository_id: 71,
            },
            tip: TIP.to_owned(),
        });
        let fixture = Fixture::default();
        assert_eq!(fixture.inspect(None).await, expected);
        assert_eq!(fixture.inspect(Some(71)).await, expected);
        assert_eq!(fixture.inspect(Some(72)).await, Err(Refused));
    }

    #[tokio::test]
    async fn rejects_other_owners_organizations_and_repository_replacements() {
        for (field, value) in [
            ("id", json!(99)),
            ("type", json!("Organization")),
            ("login", json!("other")),
        ] {
            let mut fixture = Fixture::default();
            fixture.repo["owner"][field] = value;
            assert_eq!(fixture.inspect(None).await, Err(Refused));
        }
        let mut fixture = Fixture::default();
        fixture.repo["full_name"] = json!("example/elsewhere");
        assert_eq!(fixture.inspect(None).await, Err(Refused));
    }

    #[tokio::test]
    async fn refuses_default_protected_or_differently_named_branches_and_any_active_rule() {
        let mut fixture = Fixture::default();
        fixture.repo["default_branch"] = json!(BRANCH);
        assert_eq!(fixture.inspect(None).await, Err(Refused));
        for branch in [
            json!({"name":BRANCH,"protected":true,"commit":{"sha":TIP}}),
            json!({"name":"renamed","protected":false,"commit":{"sha":TIP}}),
        ] {
            let fixture = Fixture {
                branch: Some(branch),
                ..Fixture::default()
            };
            assert_eq!(fixture.inspect(None).await, Err(Refused));
        }
        let fixture = Fixture {
            rules: json!([{"type":"new_unknown_rule"}]),
            ..Fixture::default()
        };
        assert_eq!(fixture.inspect(None).await, Err(Refused));
    }

    #[tokio::test]
    async fn missing_branch_unknown_protection_and_incomplete_rule_lists_are_indeterminate() {
        for branch in [
            None,
            Some(json!({"name":BRANCH})),
            Some(json!({"name":BRANCH,"protected":null})),
        ] {
            let fixture = Fixture {
                branch,
                ..Fixture::default()
            };
            assert_eq!(fixture.inspect(None).await, Err(Indeterminate));
        }
        let fixture = Fixture {
            rules: json!({"rules":[]}),
            ..Fixture::default()
        };
        assert_eq!(fixture.inspect(None).await, Err(Indeterminate));
        assert!(decode::<Branch>(br#"{"name":"a","protected":true,"protected":false}"#).is_err());
        assert!(decode::<Vec<serde::de::IgnoredAny>>(b"[] trailing").is_err());
    }

    #[tokio::test]
    async fn dispatch_needs_a_complete_nonzero_branch_tip() {
        for commit in [
            None,
            Some(json!(null)),
            Some(json!({})),
            Some(json!({"sha":"123"})),
            Some(json!({"sha":"0".repeat(40)})),
            Some(json!({"sha":TIP.to_ascii_uppercase()})),
            Some(json!({"sha":"a".repeat(41)})),
            Some(json!({"sha":"z".repeat(64)})),
        ] {
            let mut branch = json!({"name":BRANCH,"protected":false});
            if let Some(commit) = commit {
                branch["commit"] = commit;
            }
            let fixture = Fixture {
                branch: Some(branch),
                ..Fixture::default()
            };
            assert_eq!(fixture.inspect(Some(71)).await, Err(Indeterminate));
        }
    }

    #[tokio::test]
    async fn the_same_tip_can_become_ineligible_between_approval_and_dispatch() {
        let mut fixture = Fixture::default();
        let accepted = fixture.inspect(None).await.unwrap();
        let repository_id = Some(accepted.owner.repository_id);
        fixture.repo["default_branch"] = json!(BRANCH);
        assert_eq!(fixture.inspect(repository_id).await, Err(Refused));
        fixture.repo["default_branch"] = json!("main");
        fixture.branch.as_mut().unwrap()["protected"] = json!(true);
        assert_eq!(fixture.inspect(repository_id).await, Err(Refused));
    }

    #[test]
    fn unsafe_ref_and_repository_components_never_form_urls() {
        for name in ["other/repo/extra", "../repo", "owner/?query"] {
            assert!(matches!(Target::new(name, BRANCH), Err(Refused)));
        }
        for branch in [
            "",
            "foo/../main",
            "/main",
            "a//b",
            "name.lock",
            "wild*",
            "@{1}",
        ] {
            assert!(matches!(Target::new(NAME, branch), Err(Refused)));
        }
    }

    #[test]
    fn redirect_pagination_partial_status_and_overlarge_replies_cannot_supply_evidence() {
        let mut plain = HeaderMap::new();
        plain.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        assert_eq!(response_length(StatusCode::OK, &plain), Ok(None));
        for status in [
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::PARTIAL_CONTENT,
            StatusCode::NOT_FOUND,
            StatusCode::FORBIDDEN,
        ] {
            assert_eq!(response_length(status, &plain), Err(Indeterminate));
        }
        for (name, value) in [
            (LINK, "<next>; rel=next"),
            (LOCATION, "/renamed"),
            (CONTENT_RANGE, "bytes 0-1/4"),
            (CONTENT_LENGTH, "not-a-length"),
            (CONTENT_LENGTH, "500000"),
        ] {
            let mut headers = plain.clone();
            headers.insert(name, HeaderValue::from_static(value));
            assert_eq!(
                response_length(StatusCode::OK, &headers),
                Err(Indeterminate)
            );
        }
    }
}
