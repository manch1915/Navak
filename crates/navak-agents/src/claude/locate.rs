//! Finding the `claude` executable.
//!
//! Search order:
//! 1. the path the user configured;
//! 2. `PATH`: first `claude.exe` in any directory, then `claude.cmd`, then `claude.bat`;
//! 3. `%USERPROFILE%\.local\bin\claude.exe` (the native installer's location);
//! 4. the copy bundled with Claude Desktop,
//!    `%LOCALAPPDATA%\Claude-Data\<profile>\claude-code\<version>\<hash>\claude.exe`,
//!    highest version wins.
//!
//! A native `claude.exe` anywhere on `PATH` beats an npm `claude.cmd` shim that
//! comes earlier, because a batch shim cannot be spawned without `cmd.exe` and
//! its argument quoting rules.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{Error, Result};

const PROGRAM: &str = "claude";
const PATH_NAMES: [&str; 3] = ["claude.exe", "claude.cmd", "claude.bat"];

/// The parts of the environment the search depends on, so the logic can be
/// tested against a temporary directory.
#[derive(Debug, Clone, Default)]
pub struct LocateEnv {
    /// Value of `PATH`.
    pub path: Option<OsString>,
    /// Value of `USERPROFILE`.
    pub user_profile: Option<PathBuf>,
    /// Value of `LOCALAPPDATA`.
    pub local_app_data: Option<PathBuf>,
}

impl LocateEnv {
    /// Reads the variables from the current process environment.
    pub fn from_process() -> Self {
        Self {
            path: std::env::var_os("PATH"),
            user_profile: std::env::var_os("USERPROFILE").map(PathBuf::from),
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        }
    }
}

/// Finds `claude` using the current process environment.
///
/// # Errors
/// [`Error::ExplicitPathMissing`] when `explicit` is given but is not a file;
/// [`Error::NotFound`] when no location has the executable.
pub fn locate(explicit: Option<&Path>) -> Result<PathBuf> {
    locate_with(explicit, &LocateEnv::from_process())
}

/// Finds `claude` using the given environment. See the module docs for the order.
///
/// # Errors
/// Same as [`locate`].
pub fn locate_with(explicit: Option<&Path>, env: &LocateEnv) -> Result<PathBuf> {
    if let Some(path) = explicit {
        // A configured path that is wrong is a mistake to report, not a hint to
        // silently run some other copy.
        return if path.is_file() {
            Ok(path.to_path_buf())
        } else {
            Err(Error::ExplicitPathMissing(path.to_path_buf()))
        };
    }

    let mut searched = Vec::new();
    let dirs: Vec<PathBuf> = env
        .path
        .as_deref()
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default();
    for name in PATH_NAMES {
        for dir in &dirs {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
            searched.push(candidate);
        }
    }

    if let Some(profile) = &env.user_profile {
        let candidate = profile.join(".local").join("bin").join("claude.exe");
        if candidate.is_file() {
            return Ok(candidate);
        }
        searched.push(candidate);
    }

    if let Some(local) = &env.local_app_data {
        let root = local.join("Claude-Data");
        if let Some(found) = desktop_bundled(&root) {
            return Ok(found);
        }
        searched.push(root);
    }

    Err(Error::NotFound {
        program: PROGRAM,
        searched,
    })
}

/// The newest `claude.exe` shipped with Claude Desktop under `root`
/// (`...\Claude-Data`), across all profiles.
fn desktop_bundled(root: &Path) -> Option<PathBuf> {
    let mut best: Option<(Version, PathBuf)> = None;
    for profile in subdirs(root) {
        for version_dir in subdirs(&profile.join("claude-code")) {
            let Some(version) = version_dir
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(Version::parse)
            else {
                continue;
            };
            if best.as_ref().is_some_and(|(top, _)| *top >= version) {
                continue;
            }
            // The hash directory name is opaque; sort for a deterministic pick.
            let mut hashes = subdirs(&version_dir);
            hashes.sort();
            if let Some(exe) = hashes
                .into_iter()
                .map(|hash| hash.join("claude.exe"))
                .find(|exe| exe.is_file())
            {
                best = Some((version, exe));
            }
        }
    }
    best.map(|(_, exe)| exe)
}

/// Child directories of `dir`; unreadable or missing directories have none.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// `major.minor.patch`; anything else is not a version directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version(u64, u64, u64);

impl Version {
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|part| part.parse::<u64>().ok());
        let version = Self(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"").unwrap();
    }

    fn path_of(dirs: &[&Path]) -> Option<OsString> {
        Some(std::env::join_paths(dirs).unwrap())
    }

    #[test]
    fn explicit_existing_path_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("my-claude.exe");
        touch(&exe);
        let found = locate_with(Some(&exe), &LocateEnv::default()).unwrap();
        assert_eq!(found, exe);
    }

    #[test]
    fn explicit_missing_path_is_an_error_even_if_path_has_one() {
        let tmp = tempfile::tempdir().unwrap();
        touch(&tmp.path().join("bin").join("claude.exe"));
        let env = LocateEnv {
            path: path_of(&[&tmp.path().join("bin")]),
            ..LocateEnv::default()
        };
        let missing = tmp.path().join("nope.exe");
        assert!(matches!(
            locate_with(Some(&missing), &env),
            Err(Error::ExplicitPathMissing(_))
        ));
    }

    #[test]
    fn exe_later_on_path_beats_cmd_earlier_on_path() {
        let tmp = tempfile::tempdir().unwrap();
        let npm = tmp.path().join("npm");
        let native = tmp.path().join("native");
        touch(&npm.join("claude.cmd"));
        touch(&native.join("claude.exe"));
        let env = LocateEnv {
            path: path_of(&[&npm, &native]),
            ..LocateEnv::default()
        };
        assert_eq!(locate_with(None, &env).unwrap(), native.join("claude.exe"));
    }

    #[test]
    fn cmd_on_path_is_used_when_there_is_no_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let npm = tmp.path().join("npm");
        touch(&npm.join("claude.bat"));
        touch(&npm.join("claude.cmd"));
        let env = LocateEnv {
            path: path_of(&[&npm]),
            ..LocateEnv::default()
        };
        assert_eq!(locate_with(None, &env).unwrap(), npm.join("claude.cmd"));
    }

    #[test]
    fn user_local_bin_is_used_when_path_has_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join(".local").join("bin").join("claude.exe");
        touch(&exe);
        let env = LocateEnv {
            user_profile: Some(tmp.path().to_path_buf()),
            ..LocateEnv::default()
        };
        assert_eq!(locate_with(None, &env).unwrap(), exe);
    }

    #[test]
    fn desktop_bundle_picks_highest_semantic_version_across_profiles() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Claude-Data");
        touch(&root.join("claude_a/claude-code/2.1.99/h1/claude.exe"));
        let newest = root.join("claude_b/claude-code/2.1.330/h2/claude.exe");
        touch(&newest);
        touch(&root.join("claude_b/claude-code/2.1.4/h3/claude.exe"));
        touch(&root.join("claude_b/claude-code/latest/h4/claude.exe"));
        let env = LocateEnv {
            local_app_data: Some(tmp.path().to_path_buf()),
            ..LocateEnv::default()
        };
        assert_eq!(locate_with(None, &env).unwrap(), newest);
    }

    #[test]
    fn desktop_version_without_executable_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Claude-Data");
        fs::create_dir_all(root.join("p/claude-code/3.0.0/h")).unwrap();
        let older = root.join("p/claude-code/2.0.0/h/claude.exe");
        touch(&older);
        let env = LocateEnv {
            local_app_data: Some(tmp.path().to_path_buf()),
            ..LocateEnv::default()
        };
        assert_eq!(locate_with(None, &env).unwrap(), older);
    }

    #[test]
    fn nothing_found_lists_searched_places() {
        let tmp = tempfile::tempdir().unwrap();
        let env = LocateEnv {
            path: path_of(&[tmp.path()]),
            user_profile: Some(tmp.path().to_path_buf()),
            local_app_data: Some(tmp.path().to_path_buf()),
        };
        match locate_with(None, &env) {
            Err(Error::NotFound { searched, .. }) => assert_eq!(searched.len(), 5),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn version_parse_rejects_non_numeric_and_extra_parts() {
        assert_eq!(Version::parse("2.1.330"), Some(Version(2, 1, 330)));
        assert_eq!(Version::parse("2.1"), None);
        assert_eq!(Version::parse("2.1.3.4"), None);
        assert_eq!(Version::parse("2.1.x"), None);
    }
}
