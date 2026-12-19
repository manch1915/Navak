//! What git may and may not take from the repository when the engine carries out an
//! approved command, and where an approved push goes.
//!
//! **Hardening.** The agent can write the repository's own files (`.git/config`,
//! `.git/hooks`) before a person approves a push, and git would run whatever they name with
//! the engine's rights: a hook, an ssh program, a credential helper, a signing program. Every
//! git the engine starts for an approved entry, and the shell that runs the entry's text, gets
//! settings of the highest priority (`GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n`,
//! above every file) that switch all of that off or take it from the owner's own settings
//! (system and global) instead:
//! - hooks: `core.hooksPath` names a folder that cannot be made (it would sit inside the
//!   engine's own program file), and every hook event is switched off
//!   (`hook.<event>.enabled`), which also covers hooks named in the settings;
//! - `core.fsmonitor` off;
//! - `core.sshCommand`, `core.askPass` and the signing programs (`gpg.program`,
//!   `gpg.ssh.program`, `gpg.x509.program`): the owner's value or git's own default, never the
//!   repository's; signing a push is off;
//! - credential helpers: the list is emptied and filled again with the owner's helpers only;
//! - an address with a password in it is refused (`transfer.credentialsInUrl=die`);
//! - transports: only `http`, `https` and `ssh` (`GIT_ALLOW_PROTOCOL`), so no remote helper,
//!   no `ext::` command and no git of a folder on this machine runs; a pinned address is
//!   refused before the card already unless its scheme is one of those (in any case) or it is
//!   an `scp`-like `host:path`, and an https or http address with any user in it is refused
//!   too (a token stands in for the user as often as for the password);
//! - no object is fetched on demand from a remote the repository names as its promisor
//!   (`GIT_NO_LAZY_FETCH`; git 2.45 or newer is required to read a push);
//! - `cmd.exe` does not run a program from the folder it runs in
//!   (`NoDefaultCurrentDirectoryInExePath`).
//!
//! **Pin.** A push is sent only when it is written as a plain `git push [options] [remote]
//! [refs]`, alone. When it is held the engine reads where it goes ([`PushPin`]): the repository
//! of its folder, the remote, every address the push goes to after `pushurl`, `insteadOf` and
//! `pushInsteadOf`, and for every ref the commit it sends and the ref it lands in on the
//! remote, as git would choose it. The card shows all of that; the addresses are kept without
//! a user or password, with a SHA-256 of each full address. Right before it runs, the engine
//! reads it again: anything different and the push does not run
//! (`OutboxFailure::TargetChanged`); the entry then shows the new target and waits for a
//! person to approve that one.
//!
//! **Read without running anything of the repository.** Git never runs in the repository
//! itself to read a pin. The engine finds the repository's files on its own (`.git`, a
//! `gitdir:` file, `commondir`), refuses one on a network share, and makes a bare git folder
//! of its own for the reading: only the settings that say where a push goes are copied into
//! it (`remote.*.url`, `pushurl`, `push`, `mirror`, `remote.pushDefault`, `branch.*.remote`,
//! `pushRemote`, `merge`, `url.*.insteadOf`, `pushInsteadOf`, `push.default`), read from the
//! repository's settings files without their includes; its refs are copied and its objects
//! reached through `GIT_ALTERNATE_OBJECT_DIRECTORIES`. So nothing else the repository's
//! settings name is read or run: no include (a share would be reached), no promisor remote,
//! no `core.fsmonitor`, pager or filter.
//!
//! **A git folder of the engine's own.** The push itself, and the check of the remote after
//! it, run in a bare git folder the engine makes for that one push ([`PushDir`], in the
//! engine's data folder, removed afterwards, and removed at the next start when the engine
//! was stopped first): its settings are written by the engine (one remote with the pinned
//! addresses), the commits come from the repository through `GIT_ALTERNATE_OBJECT_DIRECTORIES`,
//! and the push sends the pinned commits to the pinned refs. Like every file of the engine's,
//! the folder is not guarded against other programs of the same user. The repository's own
//! settings (local and worktree) are never read for the push: not its proxies, credential
//! settings, push options or rewrites, nor a change made to them after the last check. The
//! owner's system and global settings still are, for signing in.
//!
//! A push to a folder on this machine is never sent: git runs the receiving side in that
//! folder's repository, with its own hooks and settings, where nothing set here reaches.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

use super::{SendSettings, git_output, git_output_in};
use navak_outbox::{Class, RuleSet, Shell, Verdict};

mod github;
mod owner;
pub(crate) use github::VerifiedOwner;
pub(crate) use owner::{OwnerBranch, OwnerPush};

/// Every hook event git knows; each is switched off for the engine's git.
const HOOK_EVENTS: [&str; 28] = [
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "proc-receive",
    "post-receive",
    "post-update",
    "reference-transaction",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
    "sendemail-validate",
    "fsmonitor-watchman",
    "p4-changelist",
    "p4-prepare-changelist",
    "p4-post-changelist",
    "p4-pre-submit",
    "post-index-change",
];

/// The only transports an approved push may use: no remote helper, no `ext::` command.
pub(super) const ALLOWED_PROTOCOLS: &str = "http:https:ssh";

/// A push goes to at most this many addresses; more and it is not sent.
const MAX_URLS: usize = 4;

/// The remote of the engine's own git folder; `REMOTE-<n>` names each address alone, for
/// the check of the remote.
const REMOTE: &str = "navak";

/// One setting git takes above every file.
pub(super) type Setting = (String, String);

/// Runs git with the given arguments: its exit code and stdout.
type GitFn<'a> = dyn Fn(&[&str]) -> Option<(i32, String)> + 'a;

/// These lookups use exit 1 for an absent value and exit 0 for a value.
type Lookup<'a> = dyn Fn(&[&str]) -> Result<Option<String>, String> + 'a;

fn lookup_value(result: Option<(i32, String)>) -> Result<Option<String>, String> {
    match result {
        Some((0, text)) => Ok(Some(text.trim().to_owned())),
        Some((1, _)) => Ok(None),
        _ => Err("Navak could not read where this push goes.".to_owned()),
    }
}

/// Programs the owner's settings may name and the repository's may not, with what git uses
/// when nobody names one.
const OWNER_PROGRAMS: [(&str, &str); 3] = [
    ("gpg.program", "gpg"),
    ("gpg.ssh.program", "ssh-keygen"),
    ("gpg.x509.program", "gpgsm"),
];

/// The settings that keep the repository's code out of every git the engine starts for an
/// approved entry; see the module's documentation. The owner's own values (system and global
/// settings) are read in a git folder of the engine's own, never in the repository.
pub(super) fn hardening(settings: &SendSettings, deadline: Instant) -> Vec<Setting> {
    let mut out: Vec<Setting> = vec![
        ("core.hooksPath".to_owned(), slashed(&no_hooks())),
        ("core.fsmonitor".to_owned(), "false".to_owned()),
        ("push.gpgSign".to_owned(), "false".to_owned()),
        ("transfer.credentialsInUrl".to_owned(), "die".to_owned()),
    ];
    out.extend(
        HOOK_EVENTS
            .iter()
            .map(|event| (format!("hook.{event}.enabled"), "false".to_owned())),
    );
    let owner = owner_settings(settings, deadline);
    let last = |key: &str| {
        owner
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    };
    let git_ssh = env_value(settings, "GIT_SSH");
    out.push((
        "core.sshCommand".to_owned(),
        ssh_command(last("core.sshcommand"), git_ssh),
    ));
    out.push((
        "core.askPass".to_owned(),
        last("core.askpass").unwrap_or_default(),
    ));
    for (key, default) in OWNER_PROGRAMS {
        out.push((
            key.to_owned(),
            last(key).unwrap_or_else(|| default.to_owned()),
        ));
    }
    // An empty helper empties the list; then the owner's own helpers, in their order.
    out.push(("credential.helper".to_owned(), String::new()));
    out.extend(
        owner
            .iter()
            .filter(|(key, _)| key.starts_with("credential.") && key.ends_with(".helper"))
            .cloned(),
    );
    out
}

/// A folder no hook can be in because it cannot be made: inside the engine's own program
/// file (a file holds no folder). When the program's path cannot be read, a folder of a
/// fresh random name that is never made.
fn no_hooks() -> PathBuf {
    match std::env::current_exe() {
        Ok(exe) if exe.is_file() => exe.join("no-hooks"),
        _ => std::env::temp_dir().join(format!("navak-no-hooks-{}", uuid::Uuid::new_v4())),
    }
}

/// `path` with forward slashes, as git writes paths.
fn slashed(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// The ssh program to set over the repository's: the owner's `core.sshCommand`, else
/// `GIT_SSH` quoted for the shell git runs the command with, else `ssh`.
fn ssh_command(owner: Option<String>, git_ssh: Option<String>) -> String {
    owner
        .or_else(|| {
            git_ssh
                .filter(|v| !v.is_empty())
                .map(|path| sh_quote(&path))
        })
        .unwrap_or_else(|| "ssh".to_owned())
}

/// `text` as one word for `sh`.
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// A variable of the environment the engine's git runs with: the sender's own first, then
/// the engine's. Only read here, to set a setting from it: git itself never sees the
/// engine's `GIT_*` variables.
fn env_value(settings: &SendSettings, name: &str) -> Option<String> {
    settings
        .env
        .iter()
        .rev()
        .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(name))
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .or_else(|| std::env::var(name).ok())
}

/// The settings of the system and global files (not the repository's) that `hardening`
/// takes over, in the order git reads them; read in a git folder of the engine's own, so no
/// repository's settings (or their includes) are read at all.
fn owner_settings(settings: &SendSettings, deadline: Instant) -> Vec<Setting> {
    let Ok(dir) = PushDir::make(&settings.work_dir, BARE_CONFIG, None) else {
        return Vec::new();
    };
    let Some((_, text)) = git_output_in(
        &[
            "config",
            "--show-scope",
            "--includes",
            "-z",
            "--get-regexp",
            r"^(core\.sshcommand|core\.askpass|credential\..*helper|gpg\.program|gpg\.ssh\.program|gpg\.x509\.program)$",
        ],
        dir.path(),
        settings,
        deadline,
        &[],
        &dir.env(),
    ) else {
        return Vec::new();
    };
    scoped(&text)
        .into_iter()
        .filter(|(scope, _, _)| matches!(scope.as_str(), "system" | "global"))
        .map(|(_, key, value)| (key, value))
        .collect()
}

/// `git config --show-scope -z` output as (scope, key, value).
fn scoped(text: &str) -> Vec<(String, String, String)> {
    // `scope NUL key LF value NUL`, repeated.
    let mut fields = text.split('\0');
    let mut out = Vec::new();
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        out.push((scope.to_owned(), key.to_owned(), value.to_owned()));
    }
    out
}

/// Where a held push goes, as read when it was held. Compared whole before it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PushPin {
    /// The repository of the folder: its git folder and when that was made, so another
    /// repository put in the same place is not taken for it.
    repo: String,
    /// The remote as the command or the branch names it: a name, or an address without a
    /// user or password.
    remote: String,
    /// Whether `remote` names a configured remote; otherwise it is an address.
    named: bool,
    /// The repository's object format (`sha1`, `sha256`).
    object_format: String,
    /// Every address the push goes to, after `pushurl`, `insteadOf` and `pushInsteadOf`,
    /// each once.
    urls: Vec<PinnedUrl>,
    /// What lands where.
    refs: Vec<PinnedRef>,
    /// Options passed on as they were written: forcing, `--atomic`, `--dry-run`.
    options: Vec<String>,
    /// The command asked for `-u`, which the engine's push does not do.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    upstream: bool,
    /// Additional local proof for Telegram's restricted route: the resolved local
    /// branch or literal full object id, after checking that the object is a commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_source: Option<String>,
}

/// One address a push goes to: kept and shown without a user or password, and known again
/// by the SHA-256 of the whole address.
#[derive(Clone, Serialize, Deserialize)]
struct PinnedUrl {
    shown: String,
    hash: String,
    /// The whole address, as read now; never kept.
    #[serde(skip)]
    full: String,
}

impl std::fmt::Debug for PinnedUrl {
    /// The address as shown, never the whole one: a pin may end up in a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedUrl")
            .field("shown", &self.shown)
            .field("hash", &self.hash)
            .finish_non_exhaustive()
    }
}

impl PartialEq for PinnedUrl {
    fn eq(&self, other: &Self) -> bool {
        self.shown == other.shown && self.hash == other.hash
    }
}

impl Eq for PinnedUrl {}

/// One ref a push sends: the object, and the ref it lands in on the remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PinnedRef {
    /// As the command or the settings named it, for the card.
    source: String,
    /// The object sent.
    object: String,
    /// The full name of the ref on the remote.
    dest: String,
    /// `+`: it may overwrite what the remote has.
    force: bool,
    /// `--force-with-lease`: the object the remote's ref must hold for the push to
    /// overwrite it, as this repository last saw it; empty for a ref that must not exist.
    lease: Option<String>,
}

/// What a push says about where it goes, read from its words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    remote: Option<String>,
    refspecs: Vec<String>,
    /// Options passed on to the engine's own push.
    options: Vec<String>,
    /// `--force-with-lease` as written, without a value.
    lease: bool,
    /// `-u` (`--set-upstream`) as written: the engine's push does not set it.
    upstream: bool,
}

/// Options that change nothing of what goes where; they are left out of the engine's push.
const DROPPED_OPTIONS: &[&str] = &[
    "-q",
    "--quiet",
    "-v",
    "--verbose",
    "--progress",
    "--no-progress",
    "--porcelain",
    "--no-verify",
    "--verify",
    "--no-atomic",
    "--thin",
    "--no-thin",
    "-4",
    "-6",
    "--ipv4",
    "--ipv6",
    "--no-signed",
    "--no-recurse-submodules",
    "--recurse-submodules=no",
    "--no-follow-tags",
];

/// Why a push is only sent written plainly, and how to write it.
const NOT_PLAIN: &str = "Navak sends a push only when it is a command of its own, written \
                         plainly: `git push [options] [remote] [refs]`. Run anything else \
                         (git add, git commit, cd) first, as separate commands, then run the \
                         push alone, for example `git push origin main`: nothing before git \
                         (no variables, wrappers or git options such as -C or -c), no quotes, \
                         variables or other shell characters. `2>&1` at the end is fine.";

/// The characters a plainly written push may have: the same words in every shell (`^` is
/// an escape in `cmd`, `,` makes a list in PowerShell).
fn plain_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || " \t._/:@+=~-".contains(c)
}

/// The remote, refs and options of `text`, when it is one plainly written `git push`; why
/// not otherwise.
pub(crate) fn target_of(verdict: &Verdict, text: &str) -> Result<Target, String> {
    let [part] = verdict.parts.as_slice() else {
        return Err(NOT_PLAIN.to_owned());
    };
    let plain_part = part.class == Class::GitPush
        && part.via.is_empty()
        && part
            .command
            .as_ref()
            .is_some_and(|words| words.program == "git" && words.env.is_empty());
    let text = text.trim();
    // The engine runs its own git, whose output it keeps whole anyway; `2>&1` only as a
    // word of its own (`main2>&1` is no plain push).
    let text = match text.strip_suffix("2>&1") {
        Some(rest) if rest.ends_with([' ', '\t']) => rest.trim_end(),
        _ => text,
    };
    if !plain_part || !text.chars().all(plain_char) {
        return Err(NOT_PLAIN.to_owned());
    }
    let mut words = text.split_whitespace();
    if words.next() != Some("git") || words.next() != Some("push") {
        return Err(NOT_PLAIN.to_owned());
    }
    let mut positionals = Vec::new();
    let mut options = Vec::new();
    let mut lease = false;
    let mut upstream = false;
    for word in words {
        match word {
            "-f" | "--force" => options.push("--force".to_owned()),
            "-n" | "--dry-run" => options.push("--dry-run".to_owned()),
            "--atomic" => options.push(word.to_owned()),
            "--force-with-lease" => lease = true,
            "-u" | "--set-upstream" => upstream = true,
            w if DROPPED_OPTIONS.contains(&w) => {}
            w if w.starts_with('-') => {
                return Err(format!(
                    "Navak does not send a push with the option {w}: it chooses or deletes \
                     refs, signs, runs a program or is not known to Navak. Push the refs by \
                     name instead (`--force-with-lease` without a value is fine)."
                ));
            }
            w => positionals.push(w.to_owned()),
        }
    }
    let mut positionals = positionals.into_iter();
    let remote = positionals.next();
    let refspecs: Vec<String> = positionals.collect();
    for refspec in &refspecs {
        let spec = refspec.strip_prefix('+').unwrap_or(refspec);
        let (source, dest) = match spec.split_once(':') {
            Some((source, dest)) => (source, Some(dest)),
            None => (spec, None),
        };
        if source.is_empty() || dest.is_some_and(|d| d.is_empty() || d == "HEAD") {
            return Err(format!(
                "Navak does not send the refspec {refspec}: it deletes a ref on the remote or \
                 names no ref there."
            ));
        }
    }
    let forced =
        options.iter().any(|o| o == "--force") || refspecs.iter().any(|r| r.starts_with('+'));
    if lease && forced {
        return Err(
            "Navak does not send --force-with-lease together with --force or a +refspec: the \
             force would overwrite whatever the remote has and the lease would guard nothing. \
             Keep one of them, for example `git push --force-with-lease origin main`."
                .to_owned(),
        );
    }
    Ok(Target {
        remote,
        refspecs,
        options,
        lease,
        upstream,
    })
}

/// The built-in classifier, read once.
pub(crate) fn builtin_rules() -> Option<&'static RuleSet> {
    static RULES: OnceLock<Option<RuleSet>> = OnceLock::new();
    RULES.get_or_init(|| RuleSet::builtin().ok()).as_ref()
}

/// SHA-256 of `text`, in hex.
fn sha256(text: &str) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Reads where a push goes now; why Navak will not send it otherwise.
pub(crate) fn read_pin(
    target: &Target,
    cwd: &Path,
    settings: &SendSettings,
    deadline: Instant,
    hardening: &[Setting],
) -> Result<PushPin, String> {
    read_pin_files(target, cwd, settings, deadline, hardening).map(|(pin, _)| pin)
}

/// As [`read_pin`], with where the repository keeps its files.
fn read_pin_files(
    target: &Target,
    cwd: &Path,
    settings: &SendSettings,
    deadline: Instant,
    hardening: &[Setting],
) -> Result<(PushPin, RepoFiles), String> {
    check_git(settings, deadline)?;
    let files = RepoFiles::find(cwd)?;
    // Git runs only in the engine's own folder, with the settings and refs copied there.
    let dir = read_folder(&files, settings, deadline, hardening)?;
    let env = dir.env();
    let git = |args: &[&str]| {
        if Instant::now() >= deadline {
            return None;
        }
        git_output_in(args, dir.path(), settings, deadline, hardening, &env)
    };
    let lookup = |args: &[&str]| lookup_value(git(args));
    let unreadable = || "Navak could not read where this push goes.".to_owned();
    let made = std::fs::metadata(&files.git_dir)
        .and_then(|m| m.created())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis());
    let repo = format!("{}|{made}", slashed(&files.git_dir));
    let object_format = lookup(&["rev-parse", "--show-object-format"])?
        .filter(|f| matches!(f.as_str(), "sha1" | "sha256"))
        .ok_or_else(unreadable)?;
    let head = if target.remote.is_none() || target.refspecs.is_empty() {
        lookup(&["symbolic-ref", "-q", "HEAD"])?.filter(|b| !b.is_empty())
    } else {
        None
    };
    let remote = match &target.remote {
        Some(remote) => remote.clone(),
        None => {
            let branch_remote = match head.as_deref() {
                Some(branch) => lookup(&["for-each-ref", "--format=%(push:remotename)", branch])?,
                None => None,
            };
            match branch_remote.filter(|r| !r.is_empty()) {
                Some(remote) => remote,
                None => lookup(&["config", "remote.pushDefault"])?
                    .filter(|r| !r.is_empty())
                    .unwrap_or_else(|| "origin".to_owned()),
            }
        }
    };
    if remote.is_empty() || remote.starts_with('-') || !remote.chars().all(plain_char) {
        return Err(unreadable());
    }
    // An address with a password goes no further, not even to git's command line.
    refuse_password(&remote)?;
    let (named, addresses) = push_urls(&remote, &git).ok_or_else(unreadable)?;
    let mut unique: Vec<String> = Vec::new();
    for url in addresses {
        // Git takes the scheme as written (`HTTPS://` is no transport it allows); the
        // engine pushes to it in lower case, as the card shows it.
        let url = lower_scheme(&url);
        if !unique.contains(&url) {
            unique.push(url);
        }
    }
    if unique.len() > MAX_URLS {
        return Err(format!(
            "This push would go to {} addresses; Navak sends a push to at most {MAX_URLS}.",
            unique.len()
        ));
    }
    let mut urls = Vec::new();
    for url in unique {
        check_url(&url)?;
        urls.push(PinnedUrl {
            shown: without_userinfo(&url),
            hash: sha256(&url),
            full: url,
        });
    }
    let mapped = named
        && lookup(&["config", "--get-all", &format!("remote.{remote}.push")])?
            .is_some_and(|v| !v.is_empty());
    if named
        && lookup(&["config", "--type=bool", &format!("remote.{remote}.mirror")])?.as_deref()
            == Some("true")
    {
        return Err(format!(
            "The remote {remote} is set up as a mirror (remote.{remote}.mirror): a push would \
             delete on it whatever this repository does not have. Navak does not send it."
        ));
    }
    let mut refs = if target.refspecs.is_empty() {
        vec![default_ref(&remote, head, mapped, &lookup)?]
    } else {
        let mut refs = Vec::new();
        for refspec in &target.refspecs {
            refs.push(named_ref(refspec, mapped, &remote, &lookup, &git)?);
        }
        refs
    };
    if target.lease {
        for pinned in &mut refs {
            pinned.lease = Some(lease_of(&remote, named, &pinned.dest, &lookup)?);
        }
    }
    let mut pin = PushPin {
        repo,
        remote: without_userinfo(&remote),
        named,
        object_format,
        urls,
        refs,
        options: target.options.clone(),
        upstream: target.upstream,
        owner_source: None,
    };
    pin.owner_source = owner::resolve_source(&pin, &|args| lookup(args).ok().flatten());
    if pin.describe().len() > navak_core::outbox::MAX_OUTBOX_RECIPIENT_BYTES {
        return Err("Where this push goes is too long to show in full.".to_owned());
    }
    Ok((pin, files))
}

/// What `--force-with-lease` expects of `dest`: the object of this repository's
/// remote-tracking ref for it, or nothing (the ref must not exist on the remote).
fn lease_of(remote: &str, named: bool, dest: &str, lookup: &Lookup<'_>) -> Result<String, String> {
    let branch = dest.strip_prefix("refs/heads/").filter(|_| named);
    let Some(branch) = branch else {
        return Err(format!(
            "--force-with-lease needs a branch of a remote by name; {dest} on {remote} is not \
             one. Navak does not send it."
        ));
    };
    Ok(lookup(&[
        "rev-parse",
        "--verify",
        "-q",
        &format!("refs/remotes/{remote}/{branch}"),
    ])?
    .unwrap_or_default())
}

/// Refuses an address that is not plainly https, http or ssh (an `scp`-like `host:path` is
/// ssh), one git would read otherwise than the card shows or take as an option, one with a
/// user or password where git would hand it on, and a folder on this machine.
fn check_url(url: &str) -> Result<(), String> {
    let shown = without_userinfo(url);
    let local = || {
        format!(
            "This push goes to a folder on this machine ({shown}). Git runs the receiving side \
             in that folder's repository, with its own hooks and settings, which Navak cannot \
             switch off; so Navak never sends a push to a local folder. Push to the remote \
             host instead, or run this push yourself."
        )
    };
    if url.contains("::") {
        return Err(format!(
            "The address {shown} names a program of its own to reach the remote \
             (<transport>::). Navak sends a push only over https, http or ssh."
        ));
    }
    // Before the rest: `u:token@host:path` also reads as a drive letter.
    refuse_password(url)?;
    match url.split_once("://") {
        Some((scheme, _)) => match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" | "ssh" => {}
            "file" => return Err(local()),
            _ => {
                return Err(format!(
                    "The address {shown} is not reached over https, http or ssh. Navak sends a \
                     push only over those."
                ));
            }
        },
        None if is_local(url) => return Err(local()),
        None => {}
    }
    if url.starts_with('-')
        || url.contains(['?', '#', '"', '\\'])
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
        || !host_of(url).is_ascii()
    {
        return Err(format!(
            "The address {shown} has characters git and the card could read differently (a \
             leading -, ?, #, a quote, a backslash, a space or a letter outside ASCII in the \
             host). Navak does not send it."
        ));
    }
    Ok(())
}

/// `url` with its scheme (`HTTPS://`) in lower case.
fn lower_scheme(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => format!("{}://{rest}", scheme.to_ascii_lowercase()),
        None => url.to_owned(),
    }
}

/// Refuses an address with a user or password in it where git would hand it on to the
/// program of the transport on its command line, where any program of the user can read it:
/// for https and http any user (a token stands in for the user as often as for the
/// password); for ssh a password. A user alone is fine for ssh, which never gets a password
/// from the address.
fn refuse_password(url: &str) -> Result<(), String> {
    let web = url.split_once("://").is_some_and(|(scheme, _)| {
        matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
    });
    match userinfo(url) {
        Some(user) if web || user.contains(':') => {
            let shown = if url.contains("://") {
                without_userinfo(url)
            } else {
                // `user:password@host:path`: the user part starts the address.
                format!("***@{}", url.get(user.len() + 1..).unwrap_or_default())
            };
            Err(format!(
                "The address {shown} holds a user, password or token. Keep the token in the \
                 Windows credential manager, not in the address; Navak does not send a push \
                 with it."
            ))
        }
        _ => Ok(()),
    }
}

/// What comes before the `@` of the host in `url` (`user` or `user:password`), if anything.
fn userinfo(url: &str) -> Option<&str> {
    let authority = authority(url);
    authority.rfind('@').map(|at| &authority[..at])
}

/// The host part of `url` and its user: up to the first `/`, `?` or `#` after `://`; for an
/// address like `user@host:path`, up to the first `/`.
fn authority(url: &str) -> &str {
    match url.split_once("://") {
        Some((_, rest)) => &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())],
        None => &url[..url.find('/').unwrap_or(url.len())],
    }
}

/// The host of `url`, without its user (and for `user@host:path`, without the path).
fn host_of(url: &str) -> &str {
    let authority = authority(url);
    let host = authority
        .rfind('@')
        .map_or(authority, |at| &authority[at + 1..]);
    if url.contains("://") {
        host
    } else {
        host.split(':').next().unwrap_or(host)
    }
}

/// Whether `url` names a folder on this machine (or a share): a `file:` address, a path
/// (absolute, relative or from `~`). Git reaches anything else over the network.
fn is_local(url: &str) -> bool {
    if url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        return true;
    }
    if url.contains("://") {
        return false;
    }
    // `host:path` is ssh, unless the part before the colon is a drive letter or holds a
    // slash.
    match url.find(':') {
        Some(colon) => {
            let before = &url[..colon];
            before.contains('/') || before.contains('\\') || has_drive(url)
        }
        None => true,
    }
}

fn has_drive(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// The ref a push that names none sends: the current branch, to where `push.default` and the
/// branch's upstream say.
fn default_ref(
    remote: &str,
    head: Option<String>,
    mapped: bool,
    lookup: &Lookup<'_>,
) -> Result<PinnedRef, String> {
    let Some(branch) = head.filter(|b| b.starts_with("refs/heads/")) else {
        return Err(
            "This push names no ref and HEAD is not on a branch: name what to push.".to_owned(),
        );
    };
    if mapped {
        return Err(mapping(remote));
    }
    let short = &branch["refs/heads/".len()..];
    let object = lookup(&["rev-parse", "--verify", "-q", &branch])?
        .ok_or_else(|| "The branch to push has no commit.".to_owned())?;
    let default = lookup(&["config", "push.default"])?
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "simple".to_owned())
        .to_ascii_lowercase();
    let upstream_remote = lookup(&["config", &format!("branch.{short}.remote")])?;
    let merge = lookup(&["config", &format!("branch.{short}.merge")])?;
    let to_upstream = upstream_remote.as_deref() == Some(remote);
    let dest = match default.as_str() {
        "current" => branch.clone(),
        "simple" => {
            if to_upstream && merge.as_ref().is_some_and(|m| *m != branch) {
                return Err(format!(
                    "The branch {short} follows a branch of another name on {remote}, and \
                     push.default=simple has git refuse such a push. Name the ref to push \
                     (git push {remote} {short}:<branch>)."
                ));
            }
            branch.clone()
        }
        "upstream" | "tracking" => match merge.filter(|m| m.starts_with("refs/") && to_upstream) {
            Some(merge) => merge,
            None => {
                return Err(format!(
                    "push.default={default} pushes to the branch's upstream, and {short} has \
                     none on {remote}: name the ref to push."
                ));
            }
        },
        other => {
            return Err(format!(
                "push.default={other} does not push one branch: name the refs to push."
            ));
        }
    };
    Ok(PinnedRef {
        source: short.to_owned(),
        object,
        dest,
        force: false,
        lease: None,
    })
}

/// Why a push the repository maps is not sent.
fn mapping(remote: &str) -> String {
    format!(
        "The repository maps where pushes to {remote} land (remote.{remote}.push). Navak does \
         not send such a push without the destination written out: git push {remote} \
         <ref>:refs/heads/<branch>."
    )
}

/// One refspec the command names: what it sends and where that lands.
fn named_ref(
    refspec: &str,
    mapped: bool,
    remote: &str,
    lookup: &Lookup<'_>,
    git: &GitFn<'_>,
) -> Result<PinnedRef, String> {
    let (force, spec) = match refspec.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, refspec),
    };
    let (source, dest) = match spec.split_once(':') {
        Some((source, dest)) => (source, Some(dest)),
        None => (spec, None),
    };
    let object = lookup(&[
        "rev-parse",
        "--verify",
        "-q",
        &format!("{source}^{{object}}"),
    ])?
    .ok_or_else(|| format!("{source} names nothing in this repository."))?;
    let full = lookup(&[
        "rev-parse",
        "--verify",
        "-q",
        "--symbolic-full-name",
        source,
    ])?
    .filter(|f| f.starts_with("refs/"));
    if full.is_none() {
        // A name that matches more than one ref is refused by git; other sources (a commit,
        // `HEAD~1`) have no name to land under.
        let heads = format!("refs/heads/{source}");
        let tags = format!("refs/tags/{source}");
        let found = git(&["for-each-ref", "--count=1", "--format=x", &heads, &tags]);
        let Some((0, found)) = found else {
            return Err("Navak could not read where this push goes.".to_owned());
        };
        if !found.trim().is_empty() {
            return Err(format!(
                "{source} names more than one ref: write it in full."
            ));
        }
    }
    let dest = match (dest, &full) {
        (Some(dest), _) if dest.starts_with("refs/") => dest.to_owned(),
        (Some(dest), Some(full)) if full.starts_with("refs/heads/") => format!("refs/heads/{dest}"),
        (Some(dest), Some(full)) if full.starts_with("refs/tags/") => format!("refs/tags/{dest}"),
        (Some(dest), _) => {
            return Err(format!(
                "Navak cannot tell where {source}:{dest} lands: write the destination in full \
                 ({source}:refs/heads/{dest})."
            ));
        }
        (None, _) if mapped => return Err(mapping(remote)),
        (None, Some(full)) => full.clone(),
        (None, None) => {
            return Err(format!(
                "{source} is not a branch or a tag: write where it lands \
                 ({source}:refs/heads/<branch>)."
            ));
        }
    };
    Ok(PinnedRef {
        source: source.to_owned(),
        object,
        dest,
        force,
        lease: None,
    })
}

/// Every address a push to `remote` goes to: a configured remote by its name, as git reads
/// it; an address after the longest `pushInsteadOf`, or else `insteadOf`, that applies.
fn push_urls(remote: &str, git: &GitFn<'_>) -> Option<(bool, Vec<String>)> {
    let (code, text) = git(&["remote", "get-url", "--push", "--all", remote])?;
    if code == 0 {
        let urls: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        return (!urls.is_empty()).then_some((true, urls));
    }
    // get-url exits with 2 when the named remote does not exist.
    if code != 2 {
        return None;
    }
    let push = rewrites(git, true)?;
    let fetch = rewrites(git, false)?;
    let url = rewrite(remote, &push)
        .or_else(|| rewrite(remote, &fetch))
        .unwrap_or_else(|| remote.to_owned());
    Some((false, vec![url]))
}

/// The `url.<base>.insteadOf` (or `pushInsteadOf`) settings as (base, prefix), in the order
/// git reads them.
fn rewrites(git: &GitFn<'_>, push: bool) -> Option<Vec<(String, String)>> {
    let suffix = if push { ".pushinsteadof" } else { ".insteadof" };
    let pattern = format!(r"^url\..*\{suffix}$");
    let (code, text) = git(&["config", "-z", "--get-regexp", &pattern])?;
    // Exit code 1: no such setting.
    if code != 0 && code != 1 {
        return None;
    }
    Some(
        text.split('\0')
            .filter_map(|entry| {
                let (key, prefix) = entry.split_once('\n')?;
                let base = key.strip_prefix("url.")?.strip_suffix(suffix)?;
                Some((base.to_owned(), prefix.to_owned()))
            })
            .collect(),
    )
}

/// `url` with the longest prefix a rewrite names replaced by its base, as git does; none
/// when no rewrite applies.
fn rewrite(url: &str, rewrites: &[(String, String)]) -> Option<String> {
    let mut best: Option<&(String, String)> = None;
    for rule in rewrites {
        if url.starts_with(rule.1.as_str()) && best.is_none_or(|b| rule.1.len() > b.1.len()) {
            best = Some(rule);
        }
    }
    best.map(|(base, prefix)| format!("{base}{}", &url[prefix.len()..]))
}

impl PushPin {
    /// The pin as kept with the entry: no address in full.
    pub(crate) fn to_text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// A pin kept with an entry; none for text this build cannot read.
    pub(crate) fn from_text(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    /// The settings above the files while the push runs: no tags that follow, no
    /// submodules, no signing.
    pub(super) fn settings(&self) -> Vec<Setting> {
        [
            ("push.followTags", "false"),
            ("push.recurseSubmodules", "no"),
            ("submodule.recurse", "false"),
            ("push.gpgSign", "false"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .to_vec()
    }

    /// The arguments of the engine's own push, in its own git folder: the pinned objects to
    /// the pinned refs of its one remote.
    pub(super) fn args(&self) -> Vec<String> {
        let mut args = vec!["push".to_owned()];
        args.extend(self.options.iter().cloned());
        args.extend(self.refs.iter().filter_map(|r| {
            r.lease
                .as_ref()
                .map(|lease| format!("--force-with-lease={}:{lease}", r.dest))
        }));
        args.push("--end-of-options".to_owned());
        args.push(REMOTE.to_owned());
        args.extend(
            self.refs
                .iter()
                .map(|r| format!("{}{}:{}", if r.force { "+" } else { "" }, r.object, r.dest)),
        );
        args
    }

    /// For each address, the arguments that list the pushed refs there, in the engine's own
    /// git folder.
    pub(super) fn listings(&self) -> Vec<Vec<String>> {
        (0..self.urls.len())
            .map(|n| {
                let mut args = vec![
                    "ls-remote".to_owned(),
                    "--end-of-options".to_owned(),
                    format!("{REMOTE}-{n}"),
                ];
                args.extend(self.refs.iter().map(|r| r.dest.clone()));
                args
            })
            .collect()
    }

    /// Each ref on the remote with the object it should hold after the push.
    pub(super) fn expected(&self) -> Vec<(String, String)> {
        self.refs
            .iter()
            .map(|r| (r.dest.clone(), r.object.clone()))
            .collect()
    }

    /// Whether the push only tries (`--dry-run`): the remote does not change.
    pub(super) fn dry_run(&self) -> bool {
        self.options.iter().any(|o| o == "--dry-run")
    }

    /// What the card shows as the recipient: every address (without a user or password in
    /// it), the remote's name, and what lands where.
    pub(crate) fn describe(&self) -> String {
        let urls: Vec<&str> = self.urls.iter().map(|u| u.shown.as_str()).collect();
        let forced = self.options.iter().any(|o| o.starts_with("--force"));
        let refs: Vec<String> = self
            .refs
            .iter()
            .map(|r| {
                let object = r.object.get(..12).unwrap_or(&r.object);
                let overwrite = match &r.lease {
                    Some(lease) if lease.is_empty() => {
                        " (only if the remote has no such ref yet)".to_owned()
                    }
                    Some(lease) => format!(
                        " (overwrites it only if the remote still has {}, as last fetched)",
                        lease.get(..12).unwrap_or(lease)
                    ),
                    None if r.force || forced => " (may overwrite what is there)".to_owned(),
                    None => String::new(),
                };
                format!("{} {object} → {}{overwrite}", r.source, r.dest)
            })
            .collect();
        let mut text = format!(
            "{} · remote {} · {}",
            urls.join(" + "),
            self.remote,
            refs.join(", ")
        );
        if self.dry_run() {
            text.push_str(" · dry run");
        }
        if self.upstream {
            text.push_str(" · upstream will not be set (-u is not applied)");
        }
        text
    }

    /// What the entry's result says after the push when the command asked for `-u`.
    pub(super) fn upstream_note(&self) -> Option<&'static str> {
        self.upstream.then_some(
            "\nNavak did not set the upstream of the branch (-u is not applied); run git branch \
             --set-upstream-to=<remote>/<branch> yourself if you need it.\n",
        )
    }
}

/// What the card shows when Navak will not send a push; the reason follows it.
pub(crate) const UNPINNED: &str = "Navak will not send this push as it is";

/// `url` with any user and password replaced by `***`. The host ends where git and curl
/// end it: at the first `/`, `?` or `#`.
fn without_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..host_end].rfind('@') {
        Some(at) => format!("{scheme}://***@{}", &rest[at + 1..]),
        None => url.to_owned(),
    }
}

/// A bare git folder of the engine's own, in the engine's data folder: for one push, for
/// reading a pin, or for reading the owner's settings. Removed when dropped; what an engine
/// that was stopped first left behind goes at the next start ([`clear_work_dir`]).
#[derive(Debug)]
pub(super) struct PushDir {
    path: PathBuf,
    /// The repository's objects, reached as alternates.
    objects: Option<String>,
}

/// The settings file of a git folder that holds nothing else.
const BARE_CONFIG: &str = "[core]\n\tbare = true\n\trepositoryformatversion = 0\n";

/// The start of the name of every folder the engine makes in its work folder.
const DIR_PREFIX: &str = "navak-";

impl PushDir {
    /// Makes a private bare repository below `work_dir` with the supplied config and alternates.
    fn make(work_dir: &Path, config: &str, objects: Option<String>) -> Result<Self, String> {
        let unmade = |_| "Navak could not make the git folder it reads or pushes from.".to_owned();
        std::fs::create_dir_all(work_dir).map_err(unmade)?;
        // Git for Windows limits the length of an absolute GIT_DIR. Keep the cleanup prefix
        // and the complete random ID while spending only 22 characters on the ID.
        let id = URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes());
        let path = work_dir.join(format!("{DIR_PREFIX}{id}"));
        std::fs::create_dir(&path).map_err(unmade)?;
        // From here on the folder is removed when `dir` is dropped.
        let dir = Self { path, objects };
        for sub in ["objects", "refs/heads", "refs/tags"] {
            std::fs::create_dir_all(dir.path.join(sub)).map_err(unmade)?;
        }
        std::fs::write(dir.path.join("HEAD"), "ref: refs/heads/navak-push\n").map_err(unmade)?;
        std::fs::write(dir.path.join("config"), config).map_err(unmade)?;
        Ok(dir)
    }

    /// Makes the folder for `pin` (read anew, with its whole addresses) under `work_dir`,
    /// taking the objects of the repository whose files are `files`.
    fn create(work_dir: &Path, pin: &PushPin, files: &RepoFiles) -> Result<Self, String> {
        let dir = Self::make(work_dir, &pin.config(), Some(files.objects()?))?;
        let shallow = files.common.join("shallow");
        if is_plain_file(&shallow) {
            std::fs::copy(&shallow, dir.path.join("shallow"))
                .map_err(|_| "Navak could not make the git folder it pushes from.".to_owned())?;
        }
        Ok(dir)
    }

    /// The folder; the engine's git runs in it.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Keep the same repository selected even if a Git helper changes its working directory.
    pub(super) fn env(&self) -> Vec<(String, String)> {
        let mut env = vec![("GIT_DIR".to_owned(), self.path.display().to_string())];
        if let Some(objects) = &self.objects {
            env.push((
                "GIT_ALTERNATE_OBJECT_DIRECTORIES".to_owned(),
                objects.clone(),
            ));
        }
        env
    }
}

/// Removes the git folders an engine that was stopped before it could remove them left in
/// `work_dir`, with the addresses written in them.
pub(super) fn clear_work_dir(work_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(work_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(DIR_PREFIX));
        if ours && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether `path` is a file of its own (not a link to one somewhere else).
fn is_plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// Whether `path` is a folder of its own (not a link to one somewhere else).
fn is_plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Why a repository on a share is not read.
const ON_SHARE: &str = "This repository, or a folder its objects are borrowed from, is on a \
                        network share or reached through a link. Navak does not read a push \
                        from there: reading it would reach out to another machine.";

/// Whether `path` names a share or a device rather than a folder on a drive.
fn on_share(path: &str) -> bool {
    let path = path.replace('/', "\\");
    match path.strip_prefix(r"\\?\") {
        Some(rest) => !has_drive(rest),
        None => path.starts_with(r"\\"),
    }
}

/// Where a repository keeps what the engine reads of it, found without running git in it.
#[derive(Debug, Clone)]
pub(super) struct RepoFiles {
    /// The git folder of the worktree (its `HEAD`).
    git_dir: PathBuf,
    /// The git folder all worktrees share: settings, refs, objects.
    common: PathBuf,
}

/// The longest file of the repository the engine reads itself (`gitdir:`, `commondir`,
/// alternates).
const SMALL_FILE: u64 = 64 * 1024;

/// The most refs copied into the folder a pin is read in.
const MAX_REF_FILES: usize = 100_000;

impl RepoFiles {
    /// The repository of `cwd`: the first folder up from it with a `.git` folder or file.
    fn find(cwd: &Path) -> Result<Self, String> {
        let not_repo = || "The folder of this push is not a git repository.".to_owned();
        if on_share(&cwd.to_string_lossy()) {
            return Err(ON_SHARE.to_owned());
        }
        for dir in cwd.ancestors() {
            let dot = dir.join(".git");
            let Ok(meta) = std::fs::symlink_metadata(&dot) else {
                continue;
            };
            let git_dir = if meta.is_dir() {
                dot
            } else if meta.is_file() {
                let text = small_file(&dot).ok_or_else(not_repo)?;
                let target = text
                    .lines()
                    .next()
                    .and_then(|line| line.strip_prefix("gitdir:"))
                    .map(str::trim)
                    .ok_or_else(not_repo)?;
                resolve(dir, target)?
            } else {
                return Err(ON_SHARE.to_owned());
            };
            let common = match small_file(&git_dir.join("commondir")) {
                Some(text) => resolve(&git_dir, text.trim())?,
                None => git_dir.clone(),
            };
            if !is_plain_dir(&git_dir)
                || !is_plain_file(&git_dir.join("HEAD"))
                || !is_plain_dir(&common)
                || !is_plain_dir(&common.join("objects"))
            {
                return Err(not_repo());
            }
            check_alternates(&common.join("objects"), 0)?;
            return Ok(Self { git_dir, common });
        }
        Err(not_repo())
    }

    /// The repository's objects, as `GIT_ALTERNATE_OBJECT_DIRECTORIES` takes them.
    fn objects(&self) -> Result<String, String> {
        Some(self.common.join("objects").display().to_string())
            .filter(|o| !o.contains(';'))
            .ok_or_else(|| "Navak could not read the objects of the repository.".to_owned())
    }
}

/// The text of a small file of its own at `path`; none for anything else.
fn small_file(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > SMALL_FILE {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// `target` as a repository file names a folder: on a drive, or relative to `base`.
fn resolve(base: &Path, target: &str) -> Result<PathBuf, String> {
    if target.is_empty() || on_share(target) {
        return Err(ON_SHARE.to_owned());
    }
    let path = Path::new(target);
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else if target.starts_with(['/', '\\']) || has_drive(target) {
        // A path from the root of the current drive, or relative to a drive's current
        // folder: neither is where git would look.
        Err(ON_SHARE.to_owned())
    } else {
        Ok(base.join(path))
    }
}

/// Refuses objects borrowed from a share (`objects/info/alternates`, as deep as git follows
/// them): git would reach it as soon as it reads an object.
fn check_alternates(objects: &Path, depth: usize) -> Result<(), String> {
    let file = objects.join("info").join("alternates");
    if std::fs::symlink_metadata(&file).is_err() {
        return Ok(());
    }
    let text = small_file(&file).ok_or_else(|| ON_SHARE.to_owned())?;
    for line in text.lines().map(|l| l.trim_end_matches('\r')) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('"') {
            return Err(ON_SHARE.to_owned());
        }
        let borrowed = resolve(objects, line)?;
        // Git follows alternates five deep.
        if depth < 5 {
            check_alternates(&borrowed, depth + 1)?;
        }
    }
    Ok(())
}

/// The settings of the repository that say where a push goes, read from its settings files
/// alone (no include) in the engine's folder `dir`: the settings file for the folder a pin
/// is read in.
fn read_config(
    files: &RepoFiles,
    dir: &PushDir,
    settings: &SendSettings,
    deadline: Instant,
    hardening: &[Setting],
) -> Result<String, String> {
    let unreadable = || "Navak could not read the settings of the repository.".to_owned();
    let list = |file: &Path| -> Result<Vec<(String, Option<String>)>, String> {
        if std::fs::symlink_metadata(file).is_err() {
            return Ok(Vec::new());
        }
        if !is_plain_file(file) {
            return Err(ON_SHARE.to_owned());
        }
        let path = file.display().to_string();
        let (code, text) = git_output_in(
            &["config", "--file", &path, "--no-includes", "-z", "--list"],
            dir.path(),
            settings,
            deadline,
            hardening,
            &dir.env(),
        )
        .ok_or_else(unreadable)?;
        if code != 0 {
            return Err(unreadable());
        }
        Ok(text
            .split('\0')
            .filter(|entry| !entry.is_empty())
            .map(|entry| match entry.split_once('\n') {
                Some((key, value)) => (key.to_owned(), Some(value.to_owned())),
                None => (entry.to_owned(), None),
            })
            .collect())
    };
    let mut entries = list(&files.common.join("config"))?;
    let last = |entries: &[(String, Option<String>)], key: &str| {
        entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| {
            v.clone()
                .unwrap_or_else(|| "true".to_owned())
                .to_ascii_lowercase()
        })
    };
    if last(&entries, "extensions.worktreeconfig")
        .is_some_and(|v| matches!(v.as_str(), "true" | "yes" | "on" | "1"))
    {
        entries.extend(list(&files.git_dir.join("config.worktree"))?);
    }
    let object_format = last(&entries, "extensions.objectformat");
    let ref_storage = last(&entries, "extensions.refstorage");
    let mut text = String::from("[core]\n\tbare = true\n");
    let mut extensions = String::new();
    match object_format.as_deref() {
        None | Some("sha1") => {}
        Some("sha256") => extensions.push_str("\tobjectFormat = sha256\n"),
        Some(_) => return Err(unreadable()),
    }
    match ref_storage.as_deref() {
        None | Some("files") => {}
        // A worktree keeps its own HEAD in its own tables; not read.
        Some("reftable") if files.git_dir == files.common => {
            extensions.push_str("\trefStorage = reftable\n");
        }
        Some(_) => return Err(unreadable()),
    }
    if extensions.is_empty() {
        text.push_str("\trepositoryformatversion = 0\n");
    } else {
        text.push_str("\trepositoryformatversion = 1\n[extensions]\n");
        text.push_str(&extensions);
    }
    for (key, value) in &entries {
        let Some((section, subsection, name)) = where_a_push_goes(key) else {
            continue;
        };
        match subsection {
            Some(sub) => text.push_str(&format!(
                "[{section} \"{}\"]\n",
                sub.replace('\\', "\\\\").replace('"', "\\\"")
            )),
            None => text.push_str(&format!("[{section}]\n")),
        }
        match value {
            Some(value) => {
                if value
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t')
                {
                    return Err(unreadable());
                }
                let value = value
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n")
                    .replace('\t', "\\t");
                text.push_str(&format!("\t{name} = \"{value}\"\n"));
            }
            None => text.push_str(&format!("\t{name}\n")),
        }
    }
    Ok(text)
}

/// `key` split into section, subsection and name when it is one of the settings that say
/// where a push goes; none for every other setting.
fn where_a_push_goes(key: &str) -> Option<(&str, Option<&str>, &str)> {
    let (section, rest) = key.split_once('.')?;
    let (subsection, name) = match rest.rfind('.') {
        Some(dot) => (Some(&rest[..dot]), &rest[dot + 1..]),
        None => (None, rest),
    };
    let kept = matches!(
        (section, subsection.is_some(), name),
        ("remote", true, "url" | "pushurl" | "push" | "mirror")
            | ("remote", false, "pushdefault")
            | ("branch", true, "remote" | "pushremote" | "merge")
            | ("url", true, "insteadof" | "pushinsteadof")
            | ("push", false, "default")
    );
    kept.then_some((section, subsection, name))
}

/// The engine's folder a pin is read in: the settings that say where a push goes, the
/// refs and `HEAD` of the repository copied, its objects as alternates.
fn read_folder(
    files: &RepoFiles,
    settings: &SendSettings,
    deadline: Instant,
    hardening: &[Setting],
) -> Result<PushDir, String> {
    let dir = PushDir::make(&settings.work_dir, BARE_CONFIG, Some(files.objects()?))?;
    let config = read_config(files, &dir, settings, deadline, hardening)?;
    let uncopied = |_| "Navak could not copy the refs of the repository.".to_owned();
    std::fs::write(dir.path.join("config"), config).map_err(uncopied)?;
    if !is_plain_file(&files.git_dir.join("HEAD")) {
        return Err(ON_SHARE.to_owned());
    }
    std::fs::copy(files.git_dir.join("HEAD"), dir.path.join("HEAD")).map_err(uncopied)?;
    let mut budget = MAX_REF_FILES;
    for sub in ["refs", "reftable"] {
        let from = files.common.join(sub);
        if is_plain_dir(&from) {
            std::fs::create_dir_all(dir.path.join(sub)).map_err(uncopied)?;
            copy_tree(&from, &dir.path.join(sub), &mut budget).map_err(uncopied)?;
        }
    }
    let packed = files.common.join("packed-refs");
    if is_plain_file(&packed) {
        std::fs::copy(&packed, dir.path.join("packed-refs")).map_err(uncopied)?;
    }
    Ok(dir)
}

/// Copies the files and folders of `from` into `to`, links left out, at most `budget`
/// entries.
fn copy_tree(from: &Path, to: &Path, budget: &mut usize) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| std::io::Error::other("too many refs"))?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_tree(&entry.path(), &target, budget)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// The oldest git a pin is read with: older git does not know `GIT_NO_LAZY_FETCH`.
const MIN_GIT: (u32, u32) = (2, 45);

/// `git version 2.45.1.windows.1` as (2, 45).
fn git_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.trim().strip_prefix("git version ")?.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// Refuses to read a pin with a git older than [`MIN_GIT`].
fn check_git(settings: &SendSettings, deadline: Instant) -> Result<(), String> {
    static VERSION: OnceLock<(u32, u32)> = OnceLock::new();
    let version = match VERSION.get() {
        Some(version) => *version,
        None => {
            let read = git_output(
                &["--version"],
                &std::env::temp_dir(),
                settings,
                deadline,
                &[],
            )
            .filter(|(code, _)| *code == 0)
            .and_then(|(_, text)| git_version(&text))
            .ok_or_else(|| "Navak could not run git to read where this push goes.".to_owned())?;
            *VERSION.get_or_init(|| read)
        }
    };
    if version < MIN_GIT {
        let (major, minor) = version;
        let (min_major, min_minor) = MIN_GIT;
        return Err(format!(
            "Navak reads where a push goes only with git {min_major}.{min_minor} or newer; this \
             git is {major}.{minor}. An older git may fetch from a remote the repository names \
             while it reads, and run that remote's programs. Update git, then try again."
        ));
    }
    Ok(())
}

impl Drop for PushDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

impl PushPin {
    /// The settings file of the engine's git folder: the object format, and the remote with
    /// every pinned address, plus one remote per address for the check.
    fn config(&self) -> String {
        let quoted =
            |value: &str| format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""));
        let mut text = String::from("[core]\n\tbare = true\n");
        if self.object_format == "sha1" {
            text.push_str("\trepositoryformatversion = 0\n");
        } else {
            text.push_str("\trepositoryformatversion = 1\n[extensions]\n\tobjectFormat = ");
            text.push_str(&self.object_format);
            text.push('\n');
        }
        text.push_str(&format!("[remote \"{REMOTE}\"]\n"));
        if let Some(first) = self.urls.first() {
            text.push_str(&format!("\turl = {}\n", quoted(&first.full)));
        }
        for url in &self.urls {
            text.push_str(&format!("\tpushurl = {}\n", quoted(&url.full)));
        }
        for (n, url) in self.urls.iter().enumerate() {
            text.push_str(&format!(
                "[remote \"{REMOTE}-{n}\"]\n\turl = {}\n",
                quoted(&url.full)
            ));
        }
        text
    }
}

/// Why a push does not run after all.
#[derive(Debug)]
pub(super) struct Changed {
    /// What the entry should show and keep now, when it could be read.
    pub(super) now: Option<Box<PushPin>>,
    /// For the person, in the entry's result.
    pub(super) why: String,
}

/// Checks a held push against its pin right before it runs: the pin read anew (with its
/// whole addresses) and the engine's own git folder to push from, or why it must not run
/// (`OutboxFailure::TargetChanged`).
pub(super) fn check(
    verdict: &Verdict,
    text: &str,
    pinned: Option<&str>,
    cwd: &Path,
    settings: &SendSettings,
    deadline: Instant,
    hardening: &[Setting],
) -> Result<(PushPin, PushDir), Changed> {
    let target = target_of(verdict, text).map_err(|why| Changed {
        now: None,
        why: format!("{why} Nothing ran."),
    })?;
    let now = read_pin_files(&target, cwd, settings, deadline, hardening);
    let Some(mut pinned) = pinned.and_then(PushPin::from_text) else {
        return Err(match now {
            Ok((now, _)) => Changed {
                now: Some(Box::new(now)),
                why: "Where this push goes was not recorded when it was held. Nothing ran; the \
                      entry now shows where it goes: approve it again to send it there."
                    .to_owned(),
            },
            Err(why) => Changed {
                now: None,
                why: format!(
                    "Where this push goes was not recorded when it was held. {why} Nothing ran."
                ),
            },
        });
    };
    let (now, files) = now.map_err(|why| Changed {
        now: None,
        why: format!("{why} Nothing ran."),
    })?;
    // The desktop check compares the original pin fields, including on older rows.
    // The restricted sender also compares the freshly resolved owner source.
    pinned.owner_source.clone_from(&now.owner_source);
    if now != pinned {
        return Err(Changed {
            now: Some(Box::new(now)),
            why: "The push no longer goes where it went when it was approved: the address of \
                  the remote, the commits it sends, where they land or the repository changed. \
                  Nothing ran; the entry now shows the new target: approve it again to send it \
                  there."
                .to_owned(),
        });
    }
    let dir = PushDir::create(&settings.work_dir, &now, &files).map_err(|why| Changed {
        now: None,
        why: format!("{why} Nothing ran."),
    })?;
    // The owner's settings may still rewrite an address (`insteadOf`): the folder must send
    // to exactly the pinned ones.
    let in_dir = |args: &[&str]| {
        git_output_in(args, dir.path(), settings, deadline, hardening, &dir.env())
            .filter(|(code, _)| *code == 0)
            .map(|(_, out)| out.lines().map(str::to_owned).collect::<Vec<_>>())
    };
    let full: Vec<String> = now.urls.iter().map(|u| u.full.clone()).collect();
    let mut same =
        in_dir(&["remote", "get-url", "--push", "--all", REMOTE]).as_ref() == Some(&full);
    for (n, url) in full.iter().enumerate() {
        same &= in_dir(&["remote", "get-url", "--all", &format!("{REMOTE}-{n}")])
            == Some(vec![url.clone()]);
    }
    if !same {
        return Err(Changed {
            now: None,
            why: "Your git settings (insteadOf) would send the push to another address than the \
                  one shown. Nothing ran."
                .to_owned(),
        });
    }
    Ok((now, dir))
}

/// Reads the pin of a command held as a push, for `Outbox`: the pin, or why Navak will not
/// send it.
pub(crate) fn pin_command(
    text: &str,
    shell: Shell,
    cwd: &Path,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
    work_dir: &Path,
) -> Result<PushPin, String> {
    let rules = builtin_rules().ok_or_else(|| "The command rules did not load.".to_owned())?;
    let verdict = rules.classify(text, shell);
    let target = target_of(&verdict, text)?;
    let settings = SendSettings {
        timeout: std::time::Duration::from_secs(15),
        env: env.to_vec(),
        work_dir: work_dir.to_path_buf(),
    };
    let deadline = Instant::now() + settings.timeout;
    let hardening = hardening(&settings, deadline);
    read_pin(&target, cwd, &settings, deadline, &hardening)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(text: &str, shell: Shell) -> Result<Target, String> {
        target_of(&RuleSet::builtin().unwrap().classify(text, shell), text)
    }

    #[cfg(windows)]
    #[test]
    fn git_reads_the_private_config_under_a_long_work_path() {
        let temp = tempfile::tempdir().unwrap();
        let padding = 184_usize.saturating_sub(temp.path().to_string_lossy().len());
        let work_dir = temp.path().join("w".repeat(padding));
        let dir = PushDir::make(
            &work_dir,
            &format!("{BARE_CONFIG}\n[fixture]\n\tmarker = private\n"),
            None,
        )
        .unwrap();
        for cwd in [dir.path(), temp.path()] {
            let out = navak_win::spawn::command("git")
                .args(["config", "--local", "--get", "fixture.marker"])
                .current_dir(cwd)
                .envs(dir.env())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "NUL")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "private");
        }
    }

    #[test]
    fn an_unreadable_ref_is_neither_missing_nor_an_empty_lease() {
        let unused = |_: &[&str]| unreachable!();
        let name = |status: Option<i32>| {
            named_ref(
                "main",
                false,
                "origin",
                &|_| lookup_value(status.map(|code| (code, String::new()))),
                &unused,
            )
        };
        let lease = |status: Option<i32>| {
            lease_of("origin", true, "refs/heads/main", &|_| {
                lookup_value(status.map(|code| (code, String::new())))
            })
        };
        assert_eq!(
            name(Some(1)).unwrap_err(),
            "main names nothing in this repository."
        );
        assert_eq!(lease(Some(1)).unwrap(), "");
        for status in [None, Some(128)] {
            assert_eq!(
                name(status).unwrap_err(),
                "Navak could not read where this push goes."
            );
            assert!(lease(status).is_err());
        }
    }

    #[test]
    fn a_push_target_should_be_read_with_its_options() {
        let t = |remote: Option<&str>, refspecs: &[&str], options: &[&str], lease: bool| {
            Ok(Target {
                remote: remote.map(str::to_owned),
                refspecs: refspecs.iter().map(|s| (*s).to_owned()).collect(),
                options: options.iter().map(|s| (*s).to_owned()).collect(),
                lease,
                upstream: false,
            })
        };

        assert_eq!(target("git push", Shell::Posix), t(None, &[], &[], false));
        assert_eq!(
            target("git push origin main", Shell::Posix),
            t(Some("origin"), &["main"], &[], false)
        );
        assert_eq!(
            target("git push -u -f origin +HEAD:fix", Shell::Posix),
            t(Some("origin"), &["+HEAD:fix"], &["--force"], false).map(|t| Target {
                upstream: true,
                ..t
            })
        );
        assert_eq!(
            target("git push -n origin main", Shell::Cmd),
            t(Some("origin"), &["main"], &["--dry-run"], false)
        );
        assert_eq!(
            target("git push --force-with-lease origin main 2>&1", Shell::Posix),
            t(Some("origin"), &["main"], &[], true)
        );
    }

    #[test]
    fn a_push_with_anything_before_or_around_git_should_not_be_pinned() {
        for (text, shell) in [
            ("GIT_CONFIG_COUNT=0 git push origin main", Shell::Posix),
            ("env -u GIT_CONFIG_COUNT git push origin main", Shell::Posix),
            ("GIT_DIR=../other/.git git push origin main", Shell::Posix),
            ("GIT_EXEC_PATH=. git push origin main", Shell::Posix),
            ("command git push origin main", Shell::Posix),
            ("exec git push origin main", Shell::Posix),
            ("sudo git push origin main", Shell::Posix),
            ("git -c core.hooksPath=x push origin main", Shell::Posix),
            ("git --exec-path=. push origin main", Shell::Posix),
            ("git --git-dir=../o/.git push origin main", Shell::Posix),
            ("git --work-tree=. push origin main", Shell::Posix),
            ("git --namespace=x push origin main", Shell::Posix),
            (
                "git --config-env=core.hooksPath=X push origin main",
                Shell::Posix,
            ),
            ("git -C other push origin main", Shell::Posix),
            ("set GIT_CONFIG_COUNT=0&& git push origin main", Shell::Cmd),
            (
                "$env:GIT_CONFIG_COUNT=0; git push origin main",
                Shell::PowerShell,
            ),
            (
                "$env:GIT_CONFIG_COUNT='0'\ngit push origin main",
                Shell::PowerShell,
            ),
            ("git push origin $BRANCH", Shell::Posix),
            (
                "git push origin main && git push upstream main",
                Shell::Posix,
            ),
            ("git add -A && git push", Shell::Posix),
            ("git push 'origin' main", Shell::Posix),
            ("git push origin main 2>&1 | tee x", Shell::Posix),
            ("git push --repo=x", Shell::Posix),
            ("git push --all", Shell::Posix),
            ("git push --mirror origin", Shell::Posix),
            ("git push --tags origin", Shell::Posix),
            ("git push --follow-tags origin", Shell::Posix),
            ("git push --delete origin main", Shell::Posix),
            ("git push --prune origin main", Shell::Posix),
            ("git push origin :main", Shell::Posix),
            ("git push origin main:", Shell::Posix),
            ("git push --signed origin main", Shell::Posix),
            (
                "git push --recurse-submodules=on-demand origin main",
                Shell::Posix,
            ),
            ("git push -o ci.skip origin main", Shell::Posix),
            ("git push --receive-pack=x origin main", Shell::Posix),
            (
                "git push --force-with-lease=main:abc origin main",
                Shell::Posix,
            ),
            ("git push --force-if-includes origin main", Shell::Posix),
            ("git svn dcommit", Shell::Posix),
        ] {
            assert!(target(text, shell).is_err(), "{shell:?}: {text}");
        }
    }

    #[test]
    fn the_longest_rewrite_should_apply_as_git_applies_it() {
        let rules = vec![
            ("https://a/".to_owned(), "x:".to_owned()),
            ("https://b/".to_owned(), "x:long/".to_owned()),
        ];
        assert_eq!(rewrite("x:long/r", &rules).as_deref(), Some("https://b/r"));
        assert_eq!(rewrite("x:r", &rules).as_deref(), Some("https://a/r"));
        assert_eq!(rewrite("y:r", &rules), None);
    }

    #[test]
    fn an_address_should_be_shown_without_its_user_or_password() {
        assert_eq!(
            without_userinfo("https://me:ghp_x@github.com/o/r.git"),
            "https://***@github.com/o/r.git"
        );
        assert_eq!(
            without_userinfo("git@github.com:o/r.git"),
            "git@github.com:o/r.git"
        );
        assert_eq!(without_userinfo("C:/x/remote.git"), "C:/x/remote.git");
        // The host ends at `?`: what follows is no user of github.com.
        assert_eq!(
            without_userinfo("https://127.0.0.1:9?@github.com/o/r.git"),
            "https://127.0.0.1:9?@github.com/o/r.git"
        );
    }

    #[test]
    fn an_address_read_otherwise_by_git_or_on_this_machine_should_be_refused() {
        for url in [
            "https://127.0.0.1:9?@github.com/owner/repo.git",
            "https://127.0.0.1:9#@github.com/owner/repo.git",
            "--upload-pack=sh evil.sh",
            "-x",
            "C:/x/r.git",
            "file:///C:/x/r.git",
            "file:r.git",
            "../r.git",
            "r.git",
            "~/r.git",
            "//server/share/r.git",
        ] {
            assert!(check_url(url).is_err(), "{url}");
        }
        for url in [
            "https://github.com/o/r.git",
            "git@github.com:o/r.git",
            "ssh://h/r.git",
            "host:r.git",
        ] {
            assert!(check_url(url).is_ok(), "{url}");
        }
    }

    #[test]
    fn git_ssh_with_spaces_should_stay_one_program() {
        assert_eq!(
            ssh_command(None, Some(r"C:\Program Files\PuTTY\plink.exe".to_owned())),
            r"'C:\Program Files\PuTTY\plink.exe'"
        );
        assert_eq!(ssh_command(None, Some("it's".to_owned())), r"'it'\''s'");
        assert_eq!(
            ssh_command(Some("ssh -i k".to_owned()), Some("x".to_owned())),
            "ssh -i k"
        );
        assert_eq!(ssh_command(None, None), "ssh");
    }

    fn pin(urls: &[&str], remote: &str) -> PushPin {
        PushPin {
            repo: "r".to_owned(),
            remote: without_userinfo(remote),
            named: false,
            object_format: "sha1".to_owned(),
            urls: urls
                .iter()
                .map(|u| PinnedUrl {
                    shown: without_userinfo(u),
                    hash: sha256(u),
                    full: (*u).to_owned(),
                })
                .collect(),
            refs: vec![PinnedRef {
                source: "main".to_owned(),
                object: "0123456789abcdef".to_owned(),
                dest: "refs/heads/prod".to_owned(),
                force: true,
                lease: None,
            }],
            options: Vec::new(),
            upstream: false,
            owner_source: None,
        }
    }

    #[test]
    fn the_card_should_show_where_each_ref_lands_and_no_password() {
        let shown = pin(&["https://u:tok@h/r.git"], "https://u:tok@h/r.git").describe();
        assert!(!shown.contains("tok"), "{shown}");
        assert!(
            shown.contains("main 0123456789ab → refs/heads/prod (may overwrite"),
            "{shown}"
        );
    }

    #[test]
    fn a_kept_pin_should_hold_no_password_and_know_its_address_by_hash() {
        let held = pin(&["https://u:tok@h/r.git"], "https://u:tok@h/r.git");
        let kept = held.to_text();
        assert!(!kept.contains("tok"), "{kept}");
        let back = PushPin::from_text(&kept).unwrap();
        assert_eq!(back, held, "the same address, known by its hash");
        let other = pin(&["https://u:other@h/r.git"], "https://u:tok@h/r.git");
        assert_ne!(back, other, "another password is another address");
    }

    #[test]
    fn the_engine_push_should_name_its_remote_after_the_end_of_options() {
        let held = pin(&["https://h/r.git"], "https://h/r.git");
        let args = held.args();
        let end = args.iter().position(|a| a == "--end-of-options").unwrap();
        assert_eq!(args[end + 1], REMOTE);
        assert!(!args.iter().any(|a| a.contains("https://")), "{args:?}");
        for listing in held.listings() {
            assert_eq!(listing[1], "--end-of-options");
        }
    }

    /// `git credential fill` in `cwd` with `env`, the machine's git settings kept out;
    /// whether it ended.
    fn credential_fill(cwd: &Path, global: &Path, env: &[(String, String)]) -> bool {
        use std::io::Write as _;
        let mut child = navak_win::spawn::command("git")
            .args(["credential", "fill"])
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", global)
            .env("GIT_TERMINAL_PROMPT", "0")
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(b"protocol=https\nhost=example.invalid\n\n");
        }
        child.wait().is_ok()
    }

    #[test]
    fn the_credential_settings_of_the_repository_should_not_reach_the_engine_git_folder() {
        let dir = tempfile::tempdir().unwrap();
        let slash = |p: &Path| p.display().to_string().replace('\\', "/");
        let global = dir.path().join("global");
        std::fs::write(&global, "").unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            navak_win::spawn::command("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &global)
                .output()
                .unwrap()
        };
        git(dir.path(), &["init", "-q", "work"]);
        let work = dir.path().join("work");
        let ran = dir.path().join("helper.ran");
        git(
            &work,
            &[
                "config",
                "credential.helper",
                &format!("!f() {{ touch '{}'; }}; f", slash(&ran)),
            ],
        );
        let mut held = pin(&["https://example.invalid/r.git"], "origin");
        held.urls[0].full = "https://example.invalid/r.git".to_owned();
        let files = RepoFiles::find(&work).unwrap();
        let push_dir = PushDir::create(&dir.path().join("pushes"), &held, &files).unwrap();

        assert!(credential_fill(push_dir.path(), &global, &push_dir.env()));
        assert!(
            !ran.exists(),
            "a credential helper of the repository ran for the engine's git"
        );
        // The same request in the repository itself does run it: the helper is real.
        assert!(credential_fill(&work, &global, &[]));
        assert!(ran.exists());
        let path = push_dir.path().to_path_buf();
        drop(push_dir);
        assert!(!path.exists(), "the engine's git folder outlived its push");
    }

    #[test]
    fn a_lease_with_a_force_should_not_be_sent() {
        for text in [
            "git push --force-with-lease -f origin main",
            "git push --force --force-with-lease origin main",
            "git push --force-with-lease origin +main",
        ] {
            assert!(target(text, Shell::Posix).is_err(), "{text}");
        }
        assert!(target("git push --force-with-lease origin main", Shell::Posix).is_ok());
    }

    #[test]
    fn joined_errors_should_be_dropped_only_as_a_word_of_their_own() {
        assert!(target("git push origin main2>&1", Shell::Posix).is_err());
        assert!(target("git push origin main 2>&1", Shell::Posix).is_ok());
    }

    #[test]
    fn an_address_with_a_password_a_space_or_a_foreign_host_should_be_refused() {
        for url in [
            "https://u:tok@127.0.0.1:9/r.git",
            "ssh://u:tok@host/r.git",
            "u:tok@host:r.git",
            "https://g\u{456}thub.com/o/r.git",
            "git@g\u{456}thub.com:o/r.git",
            "https://github.com/o/r .git",
            "https://github.com/o/r.git\t",
        ] {
            assert!(check_url(url).is_err(), "{url}");
        }
        for url in [
            "ssh://git@github.com/o/r.git",
            "git@github.com:o/r.git",
            "https://github.com/o/\u{440}\u{443}\u{441}.git",
        ] {
            assert!(check_url(url).is_ok(), "{url}");
        }
        for url in ["https://u:s3cr3t@127.0.0.1:9/r.git", "u:s3cr3t@host:r.git"] {
            let why = check_url(url).unwrap_err();
            assert!(
                why.contains("credential manager") && !why.contains("s3cr3t"),
                "{why}"
            );
        }
    }

    #[test]
    fn the_hooks_folder_should_be_one_that_cannot_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SendSettings {
            timeout: std::time::Duration::from_secs(15),
            env: Vec::new(),
            work_dir: dir.path().to_path_buf(),
        };

        let set = hardening(&settings, Instant::now() + settings.timeout);

        let hooks = &set.iter().find(|(k, _)| k == "core.hooksPath").unwrap().1;
        let parent = Path::new(hooks).parent().unwrap();
        assert!(parent.is_file(), "{hooks}: its parent is no file");
        assert!(
            set.contains(&("transfer.credentialsInUrl".to_owned(), "die".to_owned())),
            "{set:?}"
        );
    }

    #[test]
    fn a_repository_reached_through_a_share_should_not_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join(".git"), "gitdir: //127.0.0.1/share/repo.git\n").unwrap();
        assert_eq!(RepoFiles::find(&work).unwrap_err(), ON_SHARE);

        let objects = dir.path().join("objects");
        std::fs::create_dir_all(objects.join("info")).unwrap();
        for line in [
            r"\\127.0.0.1\share\objects",
            "//127.0.0.1/share/objects",
            r"\\?\UNC\h\s",
        ] {
            std::fs::write(objects.join("info").join("alternates"), line).unwrap();
            assert!(check_alternates(&objects, 0).is_err(), "{line}");
        }
        std::fs::write(
            objects.join("info").join("alternates"),
            "../other/objects\n",
        )
        .unwrap();
        assert!(check_alternates(&objects, 0).is_ok());

        assert!(on_share(r"\\server\share\x"));
        assert!(on_share(r"\\?\UNC\server\share"));
        assert!(!on_share(r"\\?\C:\x"));
        assert!(!on_share(r"C:\x"));
    }

    #[test]
    fn only_the_settings_that_say_where_a_push_goes_should_be_copied() {
        for key in [
            "remote.origin.url",
            "remote.a.b.pushurl",
            "remote.pushdefault",
            "branch.main.merge",
            "url.https://x/.insteadof",
            "push.default",
        ] {
            assert!(where_a_push_goes(key).is_some(), "{key}");
        }
        for key in [
            "include.path",
            "includeif.gitdir:x.path",
            "extensions.partialclone",
            "remote.evil.promisor",
            "remote.evil.uploadpack",
            "remote.evil.receivepack",
            "remote.evil.vcs",
            "core.fsmonitor",
            "core.sshcommand",
            "core.pager",
            "filter.x.clean",
            "diff.external",
            "credential.helper",
            "http.proxy",
        ] {
            assert!(where_a_push_goes(key).is_none(), "{key}");
        }
    }

    #[test]
    fn git_older_than_2_45_should_be_told_apart() {
        assert_eq!(git_version("git version 2.44.0.windows.1"), Some((2, 44)));
        assert!(git_version("git version 2.44.0").unwrap() < MIN_GIT);
        assert!(git_version("git version 2.45.0").unwrap() >= MIN_GIT);
        assert!(git_version("git version 3.0.0").unwrap() >= MIN_GIT);
        assert_eq!(git_version("nonsense"), None);
    }

    #[test]
    fn the_card_should_say_when_an_upstream_is_not_set() {
        let mut held = pin(&["https://h/r.git"], "origin");
        held.upstream = true;
        assert!(held.describe().contains("upstream will not be set"));
        assert!(held.upstream_note().is_some());
        held.refs[0].force = false;
        held.refs[0].lease = Some("0123456789abcdef0000".to_owned());
        assert!(
            held.describe().contains("still has 0123456789ab"),
            "{}",
            held.describe()
        );
    }

    #[test]
    fn any_user_in_a_web_address_should_be_refused_and_kept_off_the_message() {
        for url in [
            "https://ghp_xxx@github.com/o/r.git",
            "http://u@127.0.0.1:9/r.git",
            "HTTPS://ghp_xxx@github.com/o/r.git",
        ] {
            let Err(why) = check_url(url) else {
                panic!("{url} was taken");
            };
            assert!(
                why.contains("credential manager") && !why.contains("ghp_xxx"),
                "{url}: {why}"
            );
        }
        assert!(check_url("ssh://git@github.com/o/r.git").is_ok());
        assert!(check_url("git@github.com:o/r.git").is_ok());
    }

    #[test]
    fn the_debug_form_of_a_pin_should_hold_no_user_or_password() {
        let held = pin(&["https://u:tok@h/r.git"], "origin");
        let shown = format!("{held:?}");
        assert!(!shown.contains("u:tok"), "{shown}");
        assert!(shown.contains("***@h/r.git"), "{shown}");
    }

    #[test]
    fn only_web_and_ssh_addresses_should_be_taken() {
        for url in [
            "ext::sh%20-c%20x",
            "fd::0",
            "foo::https://github.com/o/r.git",
            "FILE:///C:/x/r.git",
            "File:///C:/x/r.git",
            "git://github.com/o/r.git",
            "ftp://github.com/o/r.git",
        ] {
            assert!(check_url(url).is_err(), "{url}");
        }
        for url in [
            "HTTPS://github.com/o/r.git",
            "Ssh://git@github.com/o/r.git",
            "git@github.com:o/r.git",
        ] {
            assert!(check_url(url).is_ok(), "{url}");
        }
    }

    #[test]
    fn a_scheme_in_capitals_should_be_pushed_to_in_lower_case() {
        assert_eq!(
            lower_scheme("HTTPS://github.com/O/R.git"),
            "https://github.com/O/R.git"
        );
        assert_eq!(lower_scheme("git@h:o/r.git"), "git@h:o/r.git");
    }
}
