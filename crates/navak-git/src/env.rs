//! Checks of the environment before any worktree is made.
//!
//! - [`git_version`]: the installed git, against [`MIN_GIT`].
//! - [`long_paths`]: git's own `core.longpaths` for a repository.
//! - [`probe_links`]: whether this user can make a junction and a symbolic link without
//!   administrator rights (symbolic links need developer mode or a privilege; junctions do not).
//! - [`PathBudget`]: how long the paths inside a future worktree would be, with a refusal
//!   before anything is created when Windows could not hold them.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use crate::Error;
use crate::git::Git;

/// Oldest git this crate works with: `worktree add --lock` and `worktree remove` came in
/// 2.17, `config --type=bool` in 2.18, `switch` and `restore` in 2.23.
pub const MIN_GIT: GitVersion = GitVersion {
    major: 2,
    minor: 23,
    patch: 0,
};

/// `MAX_PATH`: the classic Windows limit on a full path, terminating null included.
pub const MAX_PATH: usize = 260;
/// Longest directory path Windows creates without the `\\?\` prefix: `MAX_PATH` minus room
/// for an 8.3 file name (`CreateDirectoryW` documentation).
pub const MAX_DIR_PATH: usize = MAX_PATH - 12;

/// A git version, such as `2.56.0` from `git version 2.56.0.windows.4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GitVersion {
    /// Major version.
    pub major: u32,
    /// Minor version.
    pub minor: u32,
    /// Patch version.
    pub patch: u32,
}

impl GitVersion {
    /// Parses the output of `git --version`.
    pub fn parse(output: &str) -> Option<Self> {
        let rest = output.trim().strip_prefix("git version ")?;
        let mut numbers = rest
            .split(|c: char| !c.is_ascii_digit())
            .take(3)
            .map(|n| n.parse::<u32>().ok());
        let major = numbers.next()??;
        let minor = numbers.next()??;
        let patch = numbers.next().flatten().unwrap_or(0);
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

impl fmt::Display for GitVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The installed git version; [`Error::GitTooOld`] when older than [`MIN_GIT`].
pub fn git_version(git: &Git) -> Result<GitVersion, Error> {
    let text = git.text(None, &["--version"])?;
    let found = GitVersion::parse(&text).ok_or_else(|| Error::Parse {
        command: "--version".to_owned(),
    })?;
    if found < MIN_GIT {
        return Err(Error::GitTooOld {
            found,
            required: MIN_GIT,
        });
    }
    Ok(found)
}

/// Whether git has `core.longpaths` on for the repository at `repo` (all config levels
/// taken together). Unset counts as off.
pub fn long_paths(git: &Git, repo: &Path) -> Result<bool, Error> {
    let run = git.run(
        Some(repo),
        &["config", "--type=bool", "--get", "core.longpaths"],
    )?;
    match run.code {
        0 => Ok(String::from_utf8_lossy(&run.stdout).trim() == "true"),
        // 1: the key is not set.
        1 => Ok(false),
        status => Err(Error::Git {
            command: "config".to_owned(),
            status,
            stderr: run.stderr,
        }),
    }
}

/// Outcome of trying to make one kind of link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkCheck {
    /// The link was made (and removed again).
    Works,
    /// Windows refused; `os_error` is the Win32 error code when there was one, for example
    /// 1314 (`ERROR_PRIVILEGE_NOT_HELD`) for a symbolic link without developer mode.
    Fails {
        /// Win32 error code, if any.
        os_error: Option<i32>,
        /// Text of the error.
        message: String,
    },
}

impl LinkCheck {
    /// Whether the link could be made.
    pub fn works(&self) -> bool {
        matches!(self, Self::Works)
    }
}

/// What kinds of links this user can make on the volume of the probed folder.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LinkSupport {
    /// Directory junction.
    pub junction: LinkCheck,
    /// Symbolic link to a directory.
    pub symlink_dir: LinkCheck,
    /// Symbolic link to a file.
    pub symlink_file: LinkCheck,
}

/// Tries each kind of link inside a fresh folder under `dir` and removes everything again.
/// `dir` must exist; it should be on the volume the worktrees will live on.
pub fn probe_links(dir: &Path) -> Result<LinkSupport, Error> {
    let probe = dir.join(format!(
        "navak-link-probe-{}",
        crate::worktree::random_hex()
    ));
    fs::create_dir(&probe).map_err(|e| Error::io("create", &probe, e))?;
    let result = probe_in(&probe);
    // Links first, without entering them, then the folder.
    for name in ["junction", "symlink-dir"] {
        let link = probe.join(name);
        if navak_win::junction::is_link_dir(&link).unwrap_or(false) {
            let _ = navak_win::junction::remove(&link);
        }
    }
    let _ = fs::remove_file(probe.join("symlink-file"));
    fs::remove_dir_all(&probe).map_err(|e| Error::io("remove", &probe, e))?;
    result
}

fn probe_in(probe: &Path) -> Result<LinkSupport, Error> {
    let target_dir = probe.join("target");
    fs::create_dir(&target_dir).map_err(|e| Error::io("create", &target_dir, e))?;
    let target_file = probe.join("target.txt");
    fs::write(&target_file, b"probe").map_err(|e| Error::io("write", &target_file, e))?;

    let junction = match navak_win::junction::create(&probe.join("junction"), &target_dir) {
        Ok(()) => LinkCheck::Works,
        Err(error) => LinkCheck::Fails {
            os_error: match &error {
                navak_win::Error::Os { source, .. } => source.raw_os_error(),
                _ => None,
            },
            message: error.to_string(),
        },
    };
    let symlink_dir = io_check(std::os::windows::fs::symlink_dir(
        &target_dir,
        probe.join("symlink-dir"),
    ));
    let symlink_file = io_check(std::os::windows::fs::symlink_file(
        &target_file,
        probe.join("symlink-file"),
    ));
    Ok(LinkSupport {
        junction,
        symlink_dir,
        symlink_file,
    })
}

fn io_check(result: io::Result<()>) -> LinkCheck {
    match result {
        Ok(()) => LinkCheck::Works,
        Err(error) => LinkCheck::Fails {
            os_error: error.raw_os_error(),
            message: error.to_string(),
        },
    }
}

/// Everything [`check_environment`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Environment {
    /// Installed git.
    pub git: GitVersion,
    /// `core.longpaths` for the repository.
    pub long_paths: bool,
    /// Links this user can make.
    pub links: LinkSupport,
}

/// Runs all checks for `repo`, probing links inside `probe_dir`.
pub fn check_environment(git: &Git, repo: &Path, probe_dir: &Path) -> Result<Environment, Error> {
    Ok(Environment {
        git: git_version(git)?,
        long_paths: long_paths(git, repo)?,
        links: probe_links(probe_dir)?,
    })
}

/// Length of a path in UTF-16 units, the unit of Windows path limits.
pub fn path_len(path: &Path) -> usize {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str().encode_wide().count()
}

/// The longest path a checkout would create.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PathBudget {
    /// Length of the worktree directory, in UTF-16 units.
    pub worktree_len: usize,
    /// The tracked file with the longest path, as git names it.
    pub longest_file: Option<String>,
    /// Length of that file's full path in the worktree, in UTF-16 units.
    pub longest_len: usize,
    /// Whether git has `core.longpaths` on.
    pub long_paths: bool,
}

impl PathBudget {
    /// Measures the worktree `worktree` holding the files `files` (git's `/`-separated
    /// names).
    pub fn measure<'a>(
        worktree: &Path,
        files: impl IntoIterator<Item = &'a str>,
        long_paths: bool,
    ) -> Self {
        let worktree_len = path_len(worktree);
        let mut longest_file = None;
        let mut longest_len = worktree_len;
        for file in files {
            let len = worktree_len + 1 + file.encode_utf16().count();
            if len > longest_len {
                longest_len = len;
                longest_file = Some(file);
            }
        }
        Self {
            worktree_len,
            longest_file: longest_file.map(str::to_owned),
            longest_len,
            long_paths,
        }
    }

    /// Whether some path is over `MAX_PATH` even though git can still write it (long paths
    /// on): other programs in the session may fail on it.
    pub fn over_max_path(&self) -> bool {
        self.longest_len >= MAX_PATH
    }

    /// Refuses when Windows could not create the worktree: the directory itself over
    /// [`MAX_DIR_PATH`], or, with `core.longpaths` off, a file path of `MAX_PATH` or more.
    pub fn check(&self) -> Result<(), PathTooLong> {
        if self.worktree_len > MAX_DIR_PATH {
            return Err(PathTooLong {
                file: None,
                len: self.worktree_len,
                limit: MAX_DIR_PATH,
                long_paths: self.long_paths,
            });
        }
        if !self.long_paths && self.longest_len >= MAX_PATH {
            return Err(PathTooLong {
                file: self.longest_file.clone(),
                len: self.longest_len,
                limit: MAX_PATH - 1,
                long_paths: false,
            });
        }
        Ok(())
    }
}

/// A path in the future worktree would be too long; nothing was created.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub struct PathTooLong {
    /// The file whose path is too long; `None` when the worktree directory itself is.
    pub file: Option<String>,
    /// Its length in UTF-16 units.
    pub len: usize,
    /// The limit it breaks.
    pub limit: usize,
    /// Whether `core.longpaths` was on.
    pub long_paths: bool,
}

impl fmt::Display for PathTooLong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.file {
            None => write!(
                f,
                "the worktree folder path is {} characters, Windows allows {}; choose a shorter data folder",
                self.len, self.limit
            ),
            Some(file) => write!(
                f,
                "{file} would have a path of {} characters in the worktree, Windows allows {}; \
                 turn on git's core.longpaths or use a shorter data folder",
                self.len, self.limit
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_should_parse_from_every_known_build() {
        let v = GitVersion::parse("git version 2.56.0.windows.4\n");
        assert_eq!(
            v,
            Some(GitVersion {
                major: 2,
                minor: 56,
                patch: 0
            })
        );
        assert_eq!(
            GitVersion::parse("git version 2.39.3 (Apple Git-146)").map(|v| v.to_string()),
            Some("2.39.3".to_owned())
        );
        assert_eq!(
            GitVersion::parse("git version 2.17").map(|v| v.to_string()),
            Some("2.17.0".to_owned())
        );
        assert_eq!(GitVersion::parse("hub version 1"), None);
        assert_eq!(GitVersion::parse("git version x"), None);
        assert!(GitVersion::parse("git version 2.22.1").is_some_and(|v| v < MIN_GIT));
    }

    #[test]
    fn the_budget_should_find_the_longest_file() {
        let root = Path::new(r"C:\data\worktrees\ab12\repo");
        let budget = PathBudget::measure(root, ["a.txt", "src/deep/file.rs", "b"], false);
        assert_eq!(budget.worktree_len, root.as_os_str().len());
        assert_eq!(budget.longest_file.as_deref(), Some("src/deep/file.rs"));
        assert_eq!(budget.longest_len, root.as_os_str().len() + 1 + 16);
        assert!(budget.check().is_ok());
    }

    #[test]
    fn a_file_past_max_path_should_be_refused_only_without_long_paths() {
        let root = Path::new(r"C:\data\worktrees\ab12\repo");
        let deep = format!("{}/x.txt", "d".repeat(240));
        let off = PathBudget::measure(root, [deep.as_str()], false);
        let error = off.check().err();
        assert_eq!(
            error.as_ref().and_then(|e| e.file.as_deref()),
            Some(deep.as_str())
        );
        assert!(
            error
                .map(|e| e.to_string())
                .is_some_and(|t| t.contains("core.longpaths"))
        );
        let on = PathBudget::measure(root, [deep.as_str()], true);
        assert!(on.check().is_ok());
        assert!(on.over_max_path());
    }

    #[test]
    fn a_worktree_folder_past_the_directory_limit_should_always_be_refused() {
        let long = format!(r"C:\{}", "d".repeat(MAX_DIR_PATH));
        let budget = PathBudget::measure(Path::new(&long), std::iter::empty(), true);
        let error = budget.check().err();
        assert_eq!(error.as_ref().map(|e| e.file.is_none()), Some(true));
        assert_eq!(error.map(|e| e.limit), Some(MAX_DIR_PATH));
    }

    #[test]
    fn non_ascii_names_should_count_in_utf16_units() {
        let root = Path::new(r"C:\r");
        // One astral character is two UTF-16 units.
        let budget = PathBudget::measure(root, ["😀"], false);
        assert_eq!(budget.longest_len, 4 + 1 + 2);
    }
}
