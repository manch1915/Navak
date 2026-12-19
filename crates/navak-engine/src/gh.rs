//! `gh.*`: pull requests of a session's repository through GitHub's own CLI.
//!
//! Reading (`gh pr view`) runs `gh` directly: it changes nothing anywhere. Creating a pull
//! request and pushing leave the machine, so they never run here: the engine writes the
//! command line and puts it in the outbox, where it waits for the owner's approval and is
//! then carried out by the outbox's sender (a push the way every held push is: pinned to
//! its commits and checked against the remote). There is no other path out.
//!
//! Logs carry the session and the exit code only: never a title, a body or an address.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use navak_core::model::{SessionId, Timestamp};
use navak_core::outbox::{NewOutboxEntry, OutboxEntry, TextSource};
use navak_ipc::{ErrorCode, GhPr, GhPrCreate, GhPrView, GhPush, RpcError};
use navak_store::Store;

use crate::handler::store_error;
use crate::outbox::Outbox;

/// How long `gh pr view` may take.
const VIEW_TIMEOUT: Duration = Duration::from_secs(30);

/// The longest title `gh.pr_create` takes, in bytes.
const MAX_TITLE_BYTES: usize = 256;

/// Environment variable naming the `gh` the engine runs instead of the one on `PATH`; tests
/// point it at a fake, so they never reach GitHub.
pub const GH_PATH_ENV: &str = "NAVAK_GH";

/// What a program printed and how it ended.
pub(crate) struct Ran {
    /// The exit code; `None` when it was ended for its time.
    pub(crate) code: Option<i32>,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

/// Runs `program` with `args` in `cwd` without a console window, for at most `timeout`;
/// the process is killed when the time runs out.
pub(crate) async fn run_program(
    program: &Path,
    args: &[&OsStr],
    cwd: &Path,
    env: &[(&str, &str)],
    timeout: Duration,
) -> Result<Ran, std::io::Error> {
    let mut command = tokio::process::Command::from(navak_win::spawn::command(program));
    command
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in env {
        command.env(key, value);
    }
    let child = command.spawn()?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(output) => {
            let output = output?;
            Ok(Ran {
                code: output.status.code(),
                stdout: output.stdout,
                stderr: output.stderr,
            })
        }
        // Dropping the future kills the child (`kill_on_drop`).
        Err(_) => Ok(Ran {
            code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
    }
}

/// `gh.*`.
#[derive(Debug, Clone)]
pub(crate) struct GhOps {
    store: Store,
    outbox: Outbox,
    program: PathBuf,
}

impl GhOps {
    /// `gh` from [`GH_PATH_ENV`] or `PATH`.
    pub(crate) fn new(store: Store, outbox: Outbox) -> Self {
        let program = std::env::var_os(GH_PATH_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("gh"));
        Self::with_program(store, outbox, program)
    }

    pub(crate) fn with_program(store: Store, outbox: Outbox, program: PathBuf) -> Self {
        Self {
            store,
            outbox,
            program,
        }
    }

    /// The folder of the session, which must exist.
    async fn folder(&self, session: &SessionId) -> Result<PathBuf, RpcError> {
        let id = session.clone();
        let found = self
            .store
            .call(move |db| db.session(&id))
            .await
            .map_err(store_error)?;
        let cwd = PathBuf::from(found.cwd);
        if !cwd.is_dir() {
            return Err(RpcError::bad_request(
                "the session's folder no longer exists",
            ));
        }
        Ok(cwd)
    }

    /// `gh.pr_view`: `gh pr view --json …` in the session's folder.
    pub(crate) async fn pr_view(&self, view: GhPrView) -> Result<GhPr, RpcError> {
        let cwd = self.folder(&view.session_id).await?;
        let number = view.number.map(|n| n.to_string());
        let mut args: Vec<&OsStr> = vec![OsStr::new("pr"), OsStr::new("view")];
        if let Some(number) = &number {
            args.push(OsStr::new(number));
        }
        args.push(OsStr::new("--json"));
        args.push(OsStr::new(
            "number,title,state,url,headRefName,baseRefName,isDraft",
        ));
        let ran = run_program(
            &self.program,
            &args,
            &cwd,
            &[("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1")],
            VIEW_TIMEOUT,
        )
        .await
        .map_err(|err| {
            RpcError::new(
                ErrorCode::Unavailable,
                format!(
                    "gh could not start ({}); is GitHub CLI installed?",
                    err.kind()
                ),
            )
        })?;
        match ran.code {
            Some(0) => parse_pr(&ran.stdout),
            None => Err(RpcError::new(
                ErrorCode::Unavailable,
                "gh pr view took too long and was stopped",
            )),
            Some(code) => {
                tracing::info!(session = %view.session_id, code, "gh: pr view failed");
                Err(RpcError::not_found(format!(
                    "gh pr view failed: {}",
                    first_line(&ran.stderr)
                )))
            }
        }
    }

    /// `gh.pr_create`: `gh pr create …` put in the outbox; nothing runs here.
    pub(crate) async fn pr_create(&self, create: GhPrCreate) -> Result<OutboxEntry, RpcError> {
        let title = create.title.trim();
        if title.is_empty() || title.len() > MAX_TITLE_BYTES || title.contains('\n') {
            return Err(RpcError::bad_request(format!(
                "a title is one line of 1 to {MAX_TITLE_BYTES} bytes"
            )));
        }
        if let Some(base) = &create.base {
            check_ref(base)?;
        }
        let cwd = self.folder(&create.session_id).await?;
        let mut text = format!(
            "gh pr create --title {} --body {}",
            sh_quote(title),
            sh_quote(&create.body)
        );
        if let Some(base) = &create.base {
            text.push_str(&format!(" --base {}", sh_quote(base)));
        }
        if create.draft {
            text.push_str(" --draft");
        }
        // gh opens it in the repository it resolves from these remotes, in this order.
        let mut repository = None;
        for remote in ["upstream", "github", "origin"] {
            if let Some(found) = repository_of(&cwd, remote).await {
                repository = Some(found);
                break;
            }
        }
        let recipient = repository.map_or_else(|| "GitHub".to_owned(), |r| format!("GitHub {r}"));
        let source = if create.title_from_commit {
            // A commit message may be an agent's words: not shown as the owner's.
            TextSource::Agent
        } else {
            TextSource::Owner
        };
        self.hold(
            create.session_id,
            "pull_request",
            &recipient,
            source,
            text,
            &cwd,
        )
        .await
    }

    /// `gh.push`: `git push <remote> <branch>` put in the outbox; nothing runs here.
    pub(crate) async fn push(&self, push: GhPush) -> Result<OutboxEntry, RpcError> {
        let remote = push.remote.unwrap_or_else(|| "origin".to_owned());
        check_ref(&remote)?;
        let cwd = self.folder(&push.session_id).await?;
        let branch = match push.branch {
            Some(branch) => branch,
            None => current_branch(cwd.clone()).await?,
        };
        check_ref(&branch)?;
        let text = format!("git push {} {}", sh_quote(&remote), sh_quote(&branch));
        // The outbox names a push by where it goes (its pinned addresses and refs).
        self.hold(
            push.session_id,
            "git_push",
            &remote,
            TextSource::Owner,
            text,
            &cwd,
        )
        .await
    }

    async fn hold(
        &self,
        session_id: SessionId,
        class: &str,
        recipient: &str,
        source: TextSource,
        text: String,
        cwd: &Path,
    ) -> Result<OutboxEntry, RpcError> {
        let idempotency_key = self.key_for(&session_id, class, &text, cwd).await?;
        let new = NewOutboxEntry {
            session_id: session_id.clone(),
            class: class.to_owned(),
            recipient: recipient.to_owned(),
            source,
            translation: None,
            idempotency_key,
            cwd: Some(cwd.display().to_string()),
            text,
            created_at: now_ms(),
        };
        let (entry, _) = self
            .outbox
            .enqueue_command(new, navak_outbox::Shell::Posix)
            .await?;
        tracing::info!(session = %session_id, entry = %entry.id, class, "gh: waits in the outbox");
        Ok(entry)
    }

    /// The idempotency key of this action: named by what it does, never by when it was
    /// asked, so a second press while the first still waits is the same entry. Once the
    /// earlier ones are decided, the next is a new entry (`…:<how many before>`).
    async fn key_for(
        &self,
        session_id: &SessionId,
        class: &str,
        text: &str,
        cwd: &Path,
    ) -> Result<String, RpcError> {
        use sha2::{Digest as _, Sha256};
        let digest: String = Sha256::digest(format!("{class}\n{}\n{text}", cwd.display()))
            .iter()
            .take(12)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let prefix: String = format!("gh:{}:{digest}:", session_id.0)
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let page = self
            .outbox
            .list(navak_ipc::OutboxQuery {
                session_id: Some(session_id.clone()),
                limit: Some(navak_ipc::MAX_OUTBOX_LIMIT),
                ..navak_ipc::OutboxQuery::default()
            })
            .await?;
        let same: Vec<&OutboxEntry> = page
            .entries
            .iter()
            .filter(|entry| entry.idempotency_key.starts_with(&prefix))
            .collect();
        if let Some(waiting) = same.iter().find(|entry| {
            matches!(
                entry.state,
                navak_core::outbox::OutboxState::Pending
                    | navak_core::outbox::OutboxState::Approved
            )
        }) {
            return Ok(waiting.idempotency_key.clone());
        }
        Ok(format!("{prefix}{}", same.len()))
    }
}

/// `owner/name` of the GitHub repository `remote` of the repository at `cwd` points at;
/// `None` when there is no such remote or it is not a GitHub-shaped address.
async fn repository_of(cwd: &Path, remote: &str) -> Option<String> {
    let ran = run_program(
        Path::new("git"),
        &[
            OsStr::new("remote"),
            OsStr::new("get-url"),
            OsStr::new("--push"),
            OsStr::new(remote),
        ],
        cwd,
        &[("GIT_TERMINAL_PROMPT", "0")],
        VIEW_TIMEOUT,
    )
    .await
    .ok()?;
    if ran.code != Some(0) {
        return None;
    }
    owner_and_name(String::from_utf8_lossy(&ran.stdout).trim())
}

/// `owner/name` from a remote address: `https://host/owner/name(.git)`,
/// `ssh://git@host/owner/name`, `git@host:owner/name`.
fn owner_and_name(url: &str) -> Option<String> {
    let path = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?.1,
        // `host:path`; `C:/…` is a folder, not a host.
        None => {
            let (host, path) = url.split_once(':')?;
            if host.len() < 2 || host.contains(['/', '\\']) {
                return None;
            }
            path
        }
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.rsplit('/');
    let name = parts.next()?;
    let owner = parts.next()?;
    let plain = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (plain(owner) && plain(name)).then(|| format!("{owner}/{name}"))
}

/// The checked-out branch of the repository at `cwd`.
async fn current_branch(cwd: PathBuf) -> Result<String, RpcError> {
    tokio::task::spawn_blocking(move || {
        let repo = navak_git::Repo::open(navak_git::Git::new(), &cwd)
            .map_err(|err| RpcError::bad_request(format!("not a git repository: {err}")))?;
        let branches = repo
            .branches()
            .map_err(|err| RpcError::internal(format!("cannot read the branches: {err}")))?;
        branches
            .into_iter()
            .find(|b| b.current)
            .map(|b| b.name)
            .ok_or_else(|| RpcError::conflict("no branch is checked out; name one to push"))
    })
    .await
    .map_err(|err| RpcError::internal(err.to_string()))?
}

/// A remote or branch name the command line takes as it is: no option, no space, nothing a
/// shell reads.
fn check_ref(name: &str) -> Result<(), RpcError> {
    let plain = !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'));
    if plain {
        Ok(())
    } else {
        Err(RpcError::bad_request(
            "a remote or branch name is letters, digits, `/`, `.`, `_` and `-`",
        ))
    }
}

/// `text` in single quotes for bash.
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn first_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let line = text.lines().next().unwrap_or("").trim();
    navak_core::event::clip(line, 300)
}

/// `gh pr view --json …` output.
fn parse_pr(stdout: &[u8]) -> Result<GhPr, RpcError> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Raw {
        number: u32,
        #[serde(default)]
        title: String,
        #[serde(default)]
        state: String,
        #[serde(default)]
        url: String,
        #[serde(default)]
        head_ref_name: String,
        #[serde(default)]
        base_ref_name: String,
        #[serde(default)]
        is_draft: bool,
    }
    let raw: Raw = serde_json::from_slice(stdout)
        .map_err(|err| RpcError::internal(format!("gh pr view printed something else: {err}")))?;
    Ok(GhPr {
        number: raw.number,
        title: raw.title,
        state: raw.state,
        url: raw.url,
        head: raw.head_ref_name,
        base: raw.base_ref_name,
        draft: raw.is_draft,
    })
}

fn now_ms() -> Timestamp {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use navak_core::model::{AgentKind, NewSession, SessionClass};
    use navak_core::outbox::OutboxState;
    use navak_store::Db;

    use super::*;

    async fn fixture(dir: &Path, gh: PathBuf) -> (GhOps, SessionId, Outbox) {
        let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
        let cwd = dir.display().to_string();
        let session = store
            .call(move |db| {
                db.create_session(&NewSession {
                    provider: None,
                    agent: AgentKind::Claude,
                    cwd,
                    title: None,
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                })
            })
            .await
            .unwrap();
        let outbox = Outbox::with_publish(store.clone(), std::sync::Arc::new(|_| {}));
        (
            GhOps::with_program(store, outbox.clone(), gh),
            session.id,
            outbox,
        )
    }

    #[tokio::test]
    async fn pr_create_and_push_should_only_wait_in_the_outbox_and_pr_view_should_run_gh() {
        let dir = tempfile::tempdir().unwrap();
        // A `gh` that answers `pr view` and leaves a mark whenever it runs.
        let gh = dir.path().join("gh.cmd");
        let mark = dir.path().join("ran");
        std::fs::write(
            &gh,
            format!(
                "@echo off\r\necho ran> \"{}\"\r\necho {{\"number\":7,\"title\":\"Fix\",\"state\":\"OPEN\",\"url\":\"u\",\"headRefName\":\"feat/x\",\"baseRefName\":\"main\",\"isDraft\":true}}\r\n",
                mark.display()
            ),
        )
        .unwrap();
        let (ops, session, outbox) = fixture(dir.path(), gh).await;

        let pr = ops
            .pr_create(GhPrCreate {
                session_id: session.clone(),
                title: "Fix the 'thing'".to_owned(),
                body: "Why.\nAnd how.".to_owned(),
                base: Some("main".to_owned()),
                draft: true,
                title_from_commit: false,
            })
            .await
            .unwrap();
        let push = ops
            .push(GhPush {
                session_id: session.clone(),
                remote: None,
                branch: Some("feat/x".to_owned()),
            })
            .await
            .unwrap();
        let ran_before_view = mark.exists();
        let viewed = ops
            .pr_view(GhPrView {
                session_id: session.clone(),
                number: Some(7),
            })
            .await
            .unwrap();

        assert!(!ran_before_view, "nothing ran for create or push");
        assert_eq!(
            (pr.class.as_str(), pr.state, pr.source),
            ("pull_request", OutboxState::Pending, TextSource::Owner)
        );
        assert_eq!(
            pr.text,
            r"gh pr create --title 'Fix the '\''thing'\''' --body 'Why.
And how.' --base 'main' --draft"
        );
        assert_eq!(
            (push.class.as_str(), push.state, push.text.as_str()),
            (
                "git_push",
                OutboxState::Pending,
                "git push 'origin' 'feat/x'"
            )
        );
        assert_eq!(outbox.approved_ids().await.unwrap(), Vec::<String>::new());
        assert_eq!(
            viewed,
            GhPr {
                number: 7,
                title: "Fix".to_owned(),
                state: "OPEN".to_owned(),
                url: "u".to_owned(),
                head: "feat/x".to_owned(),
                base: "main".to_owned(),
                draft: true,
            }
        );
        assert!(mark.exists());
    }

    #[tokio::test]
    async fn a_pr_from_a_commit_message_should_name_its_repository_and_be_one_entry_per_press() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let done = navak_win::spawn::command("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widgets.git",
        ]);
        let (ops, session, outbox) = fixture(dir.path(), dir.path().join("no-gh.cmd")).await;
        let create = || GhPrCreate {
            session_id: session.clone(),
            title: "feat: thing".to_owned(),
            body: String::new(),
            base: None,
            draft: false,
            title_from_commit: true,
        };

        let first = ops.pr_create(create()).await.unwrap();
        let second = ops.pr_create(create()).await.unwrap();

        assert_eq!(first.id, second.id, "a double press is one entry");
        assert_eq!(
            outbox.list(Default::default()).await.unwrap().entries.len(),
            1
        );
        assert_eq!(first.source, TextSource::Agent);
        assert_eq!(first.recipient, "GitHub acme/widgets");
        assert!(
            !first
                .idempotency_key
                .contains(&first.created_at.to_string())
        );
        assert_eq!(
            owner_and_name("git@github.com:acme/widgets.git").as_deref(),
            Some("acme/widgets")
        );
        assert_eq!(owner_and_name("C:/repos/widgets"), None);
    }
}
