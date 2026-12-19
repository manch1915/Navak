//! Staging, unstaging and discarding one hunk or one whole file of a [`Diff`](crate::Diff).
//!
//! Before anything changes, the file is compared with what the diff saw (working-tree
//! content, or the index entry for a staged diff). If it differs, the answer is
//! [`Error::Changed`] and nothing is touched: the caller shows the diff again. A hunk is then
//! checked with `git apply --check` and applied with `git apply`, its patch fed through
//! stdin. Discarding rewrites the user's files, so it needs the caller's explicit
//! confirmation.

use std::fs;

use crate::Error;
use crate::diff::{Content, DiffTarget, FileDiff, FileStatus, Fingerprint, inside, inspect, under};
use crate::git::{Input, failed};
use crate::names::check_repo_path;
use crate::repo::Repo;

/// Which part of a file to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// The whole file.
    File,
    /// One hunk, by its index in [`FileDiff::hunks`].
    Hunk(usize),
}

/// What to do with the part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Accept: put the change into the index. For an [`DiffTarget::Unstaged`] diff.
    Stage,
    /// Take the change back out of the index; the working tree keeps it. For a
    /// [`DiffTarget::Staged`] diff.
    Unstage,
    /// Reject: undo the change in the working tree. For an [`DiffTarget::Unstaged`] diff.
    /// This rewrites (or, for an untracked file, deletes) the user's file, so nothing happens
    /// unless `confirmed` is `true`; otherwise the answer is [`Error::NotConfirmed`].
    Discard {
        /// The caller asked the user and the user agreed.
        confirmed: bool,
    },
}

impl Repo {
    /// Stages, unstages or discards `part` of `file`, taken from this repository's diff.
    pub fn apply(&self, file: &FileDiff, part: Part, action: Action) -> Result<(), Error> {
        if action == (Action::Discard { confirmed: false }) {
            return Err(Error::NotConfirmed);
        }
        check_repo_path(&file.path)?;
        if let Some(old) = &file.old_path {
            check_repo_path(old)?;
        }
        let allowed = matches!(
            (&file.target, action),
            (DiffTarget::Unstaged, Action::Stage | Action::Discard { .. })
                | (DiffTarget::Staged, Action::Unstage)
        );
        if !allowed {
            return Err(Error::invalid("action", "not available for this diff"));
        }
        if file.status == FileStatus::Unmerged {
            return Err(Error::invalid("path", "has an unresolved merge"));
        }
        self.check_unchanged(file)?;
        // A new file is one hunk; acting on it is acting on the file.
        let part = if file.status == FileStatus::Untracked {
            Part::File
        } else {
            part
        };
        match part {
            Part::Hunk(index) => self.apply_hunk(file, index, action),
            Part::File => self.apply_file(file, action),
        }
    }

    /// [`Error::Changed`] when the file's changed side is not what the diff saw.
    fn check_unchanged(&self, file: &FileDiff) -> Result<(), Error> {
        let Some(seen) = &file.fingerprint else {
            return Err(Error::invalid("action", "not available for this diff"));
        };
        let now = match file.target {
            DiffTarget::Staged => self.index_fingerprint(&file.path)?,
            _ => inspect(&self.top, &file.path, 0)?.fingerprint,
        };
        if &now != seen {
            return Err(Error::Changed(file.path.clone()));
        }
        Ok(())
    }

    fn index_fingerprint(&self, path: &str) -> Result<Fingerprint, Error> {
        let out = self.ok(&[
            "--literal-pathspecs",
            "ls-files",
            "--stage",
            "-z",
            "--",
            path,
        ])?;
        let entries: Vec<&[u8]> = out.split(|b| *b == 0).filter(|e| !e.is_empty()).collect();
        let [entry] = entries.as_slice() else {
            // None: not in the index. Several: conflict stages.
            return Ok(if entries.is_empty() {
                Fingerprint::Absent
            } else {
                Fingerprint::NotAFile
            });
        };
        // `mode oid stage\tpath`
        let entry = String::from_utf8_lossy(entry);
        let oid = entry.split(' ').nth(1).unwrap_or_default();
        Ok(Fingerprint::Blob(oid.to_owned()))
    }

    fn apply_hunk(&self, file: &FileDiff, index: usize, action: Action) -> Result<(), Error> {
        if file.content != Content::Text || file.header.is_empty() {
            return Err(Error::invalid("hunk", "only text changes have hunks"));
        }
        if matches!(file.status, FileStatus::Renamed(_) | FileStatus::Copied(_)) {
            return Err(Error::invalid("hunk", "a renamed file is handled whole"));
        }
        let hunk = file
            .hunks
            .get(index)
            .ok_or(Error::invalid("hunk", "no such hunk"))?;
        let mut patch = file.header.clone();
        patch.extend_from_slice(&hunk.raw);
        let mut args = vec!["apply", "--whitespace=nowarn"];
        match action {
            Action::Stage => args.push("--cached"),
            Action::Unstage => args.extend(["--cached", "--reverse"]),
            Action::Discard { .. } => args.push("--reverse"),
        }
        let mut check = args.clone();
        check.extend(["--check", "-"]);
        let input = || Input {
            stdin: Some(&patch),
            max_stdout: None,
        };
        let run = self.git.run_with(Some(&self.top), &check, input())?;
        if run.code != 0 {
            return Err(Error::Changed(file.path.clone()));
        }
        args.push("-");
        let run = self.git.run_with(Some(&self.top), &args, input())?;
        if run.code != 0 {
            return Err(failed(&args, run));
        }
        Ok(())
    }

    fn apply_file(&self, file: &FileDiff, action: Action) -> Result<(), Error> {
        let mut paths = vec![file.path.as_str()];
        paths.extend(file.old_path.as_deref());
        match action {
            Action::Stage => {
                let mut args = vec!["--literal-pathspecs", "add", "--all", "--"];
                args.extend(&paths);
                self.ok(&args)?;
            }
            Action::Unstage => {
                if self.head_oid()?.is_some() {
                    let mut args = vec!["--literal-pathspecs", "restore", "--staged", "--"];
                    args.extend(&paths);
                    self.ok(&args)?;
                } else {
                    let mut args = vec![
                        "--literal-pathspecs",
                        "rm",
                        "--cached",
                        "--quiet",
                        "-r",
                        "--",
                    ];
                    args.extend(&paths);
                    self.ok(&args)?;
                }
            }
            Action::Discard { .. } => {
                if file.status == FileStatus::Untracked {
                    self.delete_untracked(&file.path)?;
                } else {
                    let mut args = vec!["--literal-pathspecs", "restore", "--worktree", "--"];
                    args.extend(&paths);
                    self.ok(&args)?;
                }
            }
        }
        Ok(())
    }

    /// Deletes an untracked file; a link or junction is removed itself, never its target.
    fn delete_untracked(&self, rel: &str) -> Result<(), Error> {
        let path = under(&self.top, rel);
        let meta = fs::symlink_metadata(&path).map_err(|e| Error::io("inspect", &path, e))?;
        let parent = path.parent().unwrap_or(&self.top);
        // The directories above must not lead out of the repository through a junction.
        if parent != self.top && !inside(&self.top, parent)? {
            return Err(Error::invalid("path", "leads outside the repository"));
        }
        let result = if meta.is_dir() {
            if meta.file_type().is_symlink() || is_reparse(&meta) {
                fs::remove_dir(&path)
            } else {
                return Err(Error::invalid("path", "is a directory"));
            }
        } else {
            fs::remove_file(&path)
        };
        result.map_err(|e| Error::io("delete", &path, e))
    }
}

fn is_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    meta.file_attributes() & 0x400 != 0
}
