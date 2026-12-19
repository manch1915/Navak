//! `navak worktree …` and `navak git …`: worktrees and the working tree of a session,
//! for checking the engine's git methods by hand.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, bail};
use navak_core::review::{LineComment, LineSide};
use navak_ipc::{
    ApplyAction, Client, CreateWorktree, DiffTarget, GitApply, GitDiff, GitDiffQuery, GitStatus,
    NewWorktree, RemovalOutcome, RemoveWorktree, WorktreeRemoval,
};

use crate::args::{ApplyArg, GitAction, WorktreeAction, WorktreeOptions};
use crate::commands::{print_json, resolve};
use crate::format::short_id;

impl From<WorktreeOptions> for NewWorktree {
    fn from(options: WorktreeOptions) -> Self {
        Self {
            slug: options.slug,
            base: options.base,
            copy_files: options.copy,
            link_dirs: options.link,
        }
    }
}

impl WorktreeOptions {
    /// Whether any option was given.
    pub(crate) fn any(&self) -> bool {
        self.slug.is_some() || self.base.is_some() || !self.copy.is_empty() || !self.link.is_empty()
    }
}

/// `navak worktree …`.
pub(crate) async fn worktree(client: &Client, action: WorktreeAction) -> anyhow::Result<ExitCode> {
    match action {
        WorktreeAction::List(args) => {
            let list = client.worktrees().await?;
            if args.json {
                print_json(&list)?;
            } else if list.worktrees.is_empty() {
                println!("no worktrees");
            } else {
                for w in &list.worktrees {
                    let sessions: Vec<&str> = w.sessions.iter().map(short_id).collect();
                    println!(
                        "{}  {}  {:?}{}",
                        w.path,
                        w.branch,
                        w.state,
                        if sessions.is_empty() {
                            String::new()
                        } else {
                            format!("  sessions: {}", sessions.join(", "))
                        }
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        WorktreeAction::Create {
            repo,
            options,
            json,
        } => {
            let repo = absolute(repo)?;
            let created = client
                .create_worktree(CreateWorktree {
                    repo: repo.display().to_string(),
                    options: options.into(),
                })
                .await?;
            if json {
                print_json(&created)?;
            } else {
                println!(
                    "created {} on {}",
                    created.worktree.path, created.worktree.branch
                );
                for skipped in &created.skipped {
                    println!("  left out {}: {:?}", skipped.path, skipped.reason);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        WorktreeAction::Remove {
            path,
            force,
            dry_run,
            json,
        } => {
            let path = std::path::absolute(&path)
                .with_context(|| format!("resolving {}", path.display()))?;
            let removal = client
                .remove_worktree(RemoveWorktree {
                    path: path.display().to_string(),
                    force,
                    dry_run,
                })
                .await?;
            if json {
                print_json(&removal)?;
            } else {
                print!("{}", removal_text(&removal));
            }
            Ok(match removal.outcome {
                RemovalOutcome::NotClean => ExitCode::from(2),
                _ => ExitCode::SUCCESS,
            })
        }
    }
}

fn absolute(dir: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    match dir {
        Some(dir) => {
            std::path::absolute(&dir).with_context(|| format!("resolving {}", dir.display()))
        }
        None => std::env::current_dir().context("reading the current directory"),
    }
}

fn removal_text(removal: &WorktreeRemoval) -> String {
    let mut text = String::new();
    let _ = match removal.outcome {
        RemovalOutcome::Removed if removal.branch_kept => {
            writeln!(
                text,
                "removed; the branch is kept: it has commits found nowhere else"
            )
        }
        RemovalOutcome::Removed => writeln!(text, "removed"),
        RemovalOutcome::Deferred => writeln!(
            text,
            "a file is in use; removed on the next engine start ({})",
            removal.reason.as_deref().unwrap_or("no reason given")
        ),
        RemovalOutcome::NotClean => {
            writeln!(text, "not removed: unsaved work (use --force to lose it)")
        }
        RemovalOutcome::Checked | RemovalOutcome::Other => writeln!(text, "unsaved work:"),
    };
    if let Some(pending) = &removal.pending {
        for file in &pending.changed {
            let _ = writeln!(text, "  changed    {file}");
        }
        for file in &pending.untracked {
            let _ = writeln!(text, "  untracked  {file}");
        }
        for commit in &pending.unpushed {
            let _ = writeln!(
                text,
                "  unpushed   {} {}",
                &commit.oid[..commit.oid.len().min(8)],
                commit.subject
            );
        }
        let _ = writeln!(
            text,
            "  {} changed, {} untracked, {} commits on no remote",
            pending.changed_total,
            pending.untracked_total,
            pending.unpushed.len()
        );
    }
    text
}

/// `navak git …`.
pub(crate) async fn git(client: &Client, action: GitAction) -> anyhow::Result<ExitCode> {
    match action {
        GitAction::Status(args) => {
            let session = resolve(client, &args.id).await?;
            let status = client.git_status(session.id).await?;
            if args.json {
                print_json(&status)?;
            } else {
                print!("{}", status_text(&status));
            }
        }
        GitAction::Diff {
            id,
            staged,
            base,
            no_untracked,
            json,
        } => {
            let session = resolve(client, &id).await?;
            let (target, base) = match base {
                Some(base) => (DiffTarget::Base, Some(base).filter(|b| !b.is_empty())),
                None if staged => (DiffTarget::Staged, None),
                None => (DiffTarget::Unstaged, None),
            };
            let diff = client
                .git_diff(GitDiffQuery {
                    session_id: session.id,
                    target,
                    base,
                    untracked: no_untracked.then_some(false),
                })
                .await?;
            if json {
                print_json(&diff)?;
            } else {
                print!("{}", diff_text(&diff));
            }
        }
        GitAction::Apply {
            id,
            path,
            hunk,
            action,
            yes,
        } => {
            let session = resolve(client, &id).await?;
            if action == ApplyArg::Discard && !yes {
                bail!("discarding loses the change; add --yes to confirm");
            }
            let target = if action == ApplyArg::Unstage {
                DiffTarget::Staged
            } else {
                DiffTarget::Unstaged
            };
            // The revision of what is shown now: the engine refuses if it changes before
            // the action lands.
            let diff = client
                .git_diff(GitDiffQuery {
                    session_id: session.id.clone(),
                    target,
                    base: None,
                    untracked: None,
                })
                .await?;
            let file = diff
                .files
                .iter()
                .find(|f| f.path == path)
                .with_context(|| format!("{path} is not in the diff"))?;
            let hunk = match hunk {
                Some(0) => bail!("hunks count from 1"),
                Some(n) => Some(n - 1),
                None => None,
            };
            client
                .git_apply(GitApply {
                    session_id: session.id.clone(),
                    target,
                    path: path.clone(),
                    hunk,
                    revision: file.revision.clone(),
                    action: match action {
                        ApplyArg::Stage => ApplyAction::Stage,
                        ApplyArg::Unstage => ApplyAction::Unstage,
                        ApplyArg::Discard => ApplyAction::Discard,
                    },
                    confirmed: yes,
                })
                .await?;
            let what = match hunk {
                Some(n) => format!("hunk {} of {path}", n + 1),
                None => path,
            };
            let done = match action {
                ApplyArg::Stage => "staged",
                ApplyArg::Unstage => "unstaged",
                ApplyArg::Discard => "discarded",
            };
            println!("{}: {done} {what}", short_id(&session.id));
        }
        GitAction::Commit { id, message } => {
            let session = resolve(client, &id).await?;
            let committed = client.git_commit(session.id.clone(), message).await?;
            println!("{}: committed {}", short_id(&session.id), committed.oid);
        }
        GitAction::Branches(args) => {
            let session = resolve(client, &args.id).await?;
            let branches = client.git_branches(session.id).await?;
            if args.json {
                print_json(&branches)?;
            } else {
                for b in &branches.branches {
                    let mark = if b.current { "*" } else { " " };
                    let upstream = b
                        .upstream
                        .as_deref()
                        .map(|u| format!(" [{u}]"))
                        .unwrap_or_default();
                    println!(
                        "{mark} {} {}{upstream}",
                        b.name,
                        &b.oid[..b.oid.len().min(8)]
                    );
                }
            }
        }
        GitAction::Switch { id, branch } => {
            let session = resolve(client, &id).await?;
            client
                .git_switch(session.id.clone(), branch.clone())
                .await?;
            println!("{}: on {branch}", short_id(&session.id));
        }
        GitAction::Branch { id, name, start } => {
            let session = resolve(client, &id).await?;
            client
                .git_branch_create(session.id.clone(), name.clone(), start)
                .await?;
            println!("{}: created branch {name}", short_id(&session.id));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn status_text(status: &GitStatus) -> String {
    let mut text = String::new();
    let branch = &status.branch;
    let _ = writeln!(
        text,
        "{} on {}{}",
        status.root,
        branch.head.as_deref().unwrap_or("(detached)"),
        match (branch.ahead, branch.behind) {
            (Some(a), Some(b)) if a + b > 0 => format!(" (ahead {a}, behind {b})"),
            _ => String::new(),
        }
    );
    for entry in &status.entries {
        let _ = writeln!(
            text,
            "  {:?}/{:?}  {}{}",
            entry.index,
            entry.worktree,
            entry
                .orig_path
                .as_deref()
                .map(|o| format!("{o} -> "))
                .unwrap_or_default(),
            entry.path
        );
    }
    if status.entries.is_empty() {
        let _ = writeln!(text, "  clean");
    }
    text
}

fn diff_text(diff: &GitDiff) -> String {
    let mut text = String::new();
    for file in &diff.files {
        let _ = writeln!(
            text,
            "{:?} {}{}",
            file.status,
            file.old_path
                .as_deref()
                .map(|o| format!("{o} -> "))
                .unwrap_or_default(),
            file.path
        );
        for (n, hunk) in file.hunks.iter().enumerate() {
            let mark = hunk
                .mark
                .map(|m| format!(" [{m:?}]").to_lowercase())
                .unwrap_or_default();
            let _ = writeln!(
                text,
                "  hunk {} @@ -{},{} +{},{} @@ {}{mark}",
                n + 1,
                hunk.old_start,
                hunk.old_lines,
                hunk.new_start,
                hunk.new_lines,
                hunk.section
            );
            for line in &hunk.lines {
                let _ = writeln!(text, "    {line}");
            }
        }
        if file.truncated {
            let _ = writeln!(text, "  (more changes left out)");
        }
    }
    if diff.files.is_empty() {
        let _ = writeln!(text, "no changes");
    }
    text
}

/// Comments of `navak send --comment FILE:LINE=TEXT`, each with its line quoted from the
/// session's unstaged diff, or else its staged one.
pub(crate) async fn comments(
    client: &Client,
    session: &navak_core::model::SessionId,
    specs: &[String],
) -> anyhow::Result<Vec<LineComment>> {
    let mut diffs = Vec::new();
    for target in [DiffTarget::Unstaged, DiffTarget::Staged] {
        diffs.push(
            client
                .git_diff(GitDiffQuery {
                    session_id: session.clone(),
                    target,
                    base: None,
                    untracked: None,
                })
                .await?,
        );
    }
    specs
        .iter()
        .map(|spec| {
            let (place, text) = spec
                .split_once('=')
                .with_context(|| format!("{spec:?}: expected FILE:LINE=TEXT"))?;
            let (path, line) = place
                .rsplit_once(':')
                .with_context(|| format!("{spec:?}: expected FILE:LINE=TEXT"))?;
            let line: u32 = line
                .trim()
                .parse()
                .with_context(|| format!("{spec:?}: the line is not a number"))?;
            let path = path.replace('\\', "/");
            let quote = diffs
                .iter()
                .find_map(|diff| quote_of(diff, &path, line))
                .unwrap_or_default();
            Ok(LineComment {
                path,
                line,
                side: LineSide::New,
                quote,
                text: text.to_owned(),
            })
        })
        .collect()
}

/// The text of line `line` (new side) of `path` in `diff`, if a hunk shows it.
fn quote_of(diff: &GitDiff, path: &str, line: u32) -> Option<String> {
    let file = diff.files.iter().find(|f| f.path == path)?;
    for hunk in &file.hunks {
        let mut new_no = hunk.new_start;
        for text in &hunk.lines {
            let mut chars = text.chars();
            if let Some('+' | ' ') = chars.next() {
                if new_no == line {
                    return Some(chars.as_str().to_owned());
                }
                new_no += 1;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quote_should_be_the_line_on_the_new_side() {
        let diff: GitDiff = serde_json::from_value(serde_json::json!({
            "target":"unstaged","files":[{"path":"a.rs","status":"modified","content":"text",
            "revision":"r","hunks":[{"id":"h","old_start":4,"old_lines":3,"new_start":4,
            "new_lines":3,"lines":[" four","-five","+FIVE"," six"]}]}]}))
        .unwrap();

        assert_eq!(quote_of(&diff, "a.rs", 5).as_deref(), Some("FIVE"));
        assert_eq!(quote_of(&diff, "a.rs", 6).as_deref(), Some("six"));
        assert_eq!(quote_of(&diff, "a.rs", 9), None);
        assert_eq!(quote_of(&diff, "b.rs", 5), None);
    }
}
