//! A throwaway repository with git isolated from the user's configuration.

#![allow(dead_code, unreachable_pub, missing_docs)]
#![allow(
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use navak_git::{Git, Worktrees};

/// A temporary folder with a repository `repo` (one commit on `main`), a data folder and a
/// git that reads no global or system configuration.
pub struct Sandbox {
    pub dir: tempfile::TempDir,
    pub repo: PathBuf,
    pub data: PathBuf,
    env: Vec<(OsString, OsString)>,
}

impl Sandbox {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let global = dir.path().join("gitconfig");
        std::fs::write(&global, b"").expect("empty global config");
        let env: Vec<(OsString, OsString)> = [
            ("GIT_CONFIG_GLOBAL", global.as_os_str().to_owned()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_AUTHOR_NAME", "Test".into()),
            ("GIT_AUTHOR_EMAIL", "test@example.invalid".into()),
            ("GIT_COMMITTER_NAME", "Test".into()),
            ("GIT_COMMITTER_EMAIL", "test@example.invalid".into()),
            // Messages in English whatever the system language; nothing asserts on them, but
            // failures read the same everywhere.
            ("LC_ALL", "C".into()),
            ("LANGUAGE", "C".into()),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), v))
        .collect();
        let repo = dir.path().join("repo");
        let data = dir.path().join("data");
        std::fs::create_dir(&repo).expect("repo dir");
        let sandbox = Self {
            dir,
            repo,
            data,
            env,
        };
        sandbox.git_in(&sandbox.repo, &["init", "-q", "-b", "main"]);
        sandbox.write("a.txt", "one\ntwo\nthree\nfour\nfive\n");
        sandbox.write(".gitignore", ".env\n/node_modules/\n");
        sandbox.commit_all("first");
        sandbox
    }

    /// The crate's git runner with the same isolation.
    pub fn git(&self) -> Git {
        let mut git = Git::new();
        for (k, v) in &self.env {
            git = git.env(k.clone(), v.clone());
        }
        git
    }

    pub fn worktrees(&self) -> Worktrees {
        Worktrees::new(self.git(), &self.data)
    }

    /// Runs git in `cwd`, asserts success, returns stdout.
    pub fn git_in(&self, cwd: &Path, args: &[&str]) -> String {
        let output = self.git_raw(cwd, args);
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Runs git in `cwd` and returns whatever happened.
    pub fn git_raw(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        let mut command = navak_win::spawn::command("git");
        command
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
        for (k, v) in &self.env {
            command.env(k, v);
        }
        command.output().expect("run git")
    }

    pub fn write(&self, rel: &str, text: &str) {
        write_in(&self.repo, rel, text);
    }

    pub fn commit_all(&self, message: &str) {
        self.git_in(&self.repo, &["add", "-A"]);
        self.git_in(&self.repo, &["commit", "-q", "-m", message]);
    }

    /// Bucket folders under the worktree root.
    pub fn buckets(&self) -> usize {
        match std::fs::read_dir(self.data.join("worktrees")) {
            Ok(entries) => entries.count(),
            Err(_) => 0,
        }
    }

    /// Paths of the worktrees git knows for the main repository, main one included.
    pub fn git_worktrees(&self) -> Vec<String> {
        self.git_in(&self.repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter_map(|l| l.strip_prefix("worktree "))
            .map(str::to_owned)
            .collect()
    }
}

pub fn write_in(base: &Path, rel: &str, text: &str) {
    let path = base.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent dir");
    }
    std::fs::write(path, text).expect("write file");
}
