//! Finding the native `codex.exe`.
//!
//! The npm package puts a `codex.cmd` shim on `PATH` that starts `node`
//! with `codex.js`, which in turn starts the native `codex.exe`. Navak runs
//! the native executable directly: the shim adds a `node` and a `conhost`
//! process (about 60 MB) and the batch file cannot be started without
//! `cmd.exe`.
//!
//! Only absolute locations are searched: an empty or relative `PATH` entry
//! (which would resolve against the engine's working directory) is skipped,
//! and a configured path must be absolute.
//!
//! Search order:
//! 1. the path the user configured;
//! 2. `codex.exe` in a `PATH` directory (a standalone install);
//! 3. for every `PATH` directory with a `codex.cmd` or `codex` shim, the
//!    package's native binary next to it, in the layouts npm uses:
//!    `node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/<triple>/bin/codex.exe`
//!    (seen with 0.173.0), `node_modules/@openai/codex-win32-x64/vendor/…`
//!    and `node_modules/@openai/codex/vendor/…`;
//! 4. the same under `%APPDATA%\npm`, npm's default global folder.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{Error, Result};

const PROGRAM: &str = "codex";
const TRIPLE: &str = "x86_64-pc-windows-msvc";
const SHIMS: [&str; 2] = ["codex.cmd", "codex"];

/// The parts of the environment the search depends on.
#[derive(Debug, Clone, Default)]
pub struct LocateEnv {
    /// Value of `PATH`.
    pub path: Option<OsString>,
    /// Value of `APPDATA`.
    pub app_data: Option<PathBuf>,
}

impl LocateEnv {
    /// Reads the variables from the current process environment.
    pub fn from_process() -> Self {
        Self {
            path: std::env::var_os("PATH"),
            app_data: std::env::var_os("APPDATA").map(PathBuf::from),
        }
    }
}

/// Finds `codex.exe` using the current process environment.
///
/// # Errors
/// [`Error::ExplicitPathMissing`] when `explicit` is given but is not a file;
/// [`Error::NotFound`] when no location has the executable.
pub fn locate(explicit: Option<&Path>) -> Result<PathBuf> {
    locate_with(explicit, &LocateEnv::from_process())
}

/// Finds `codex.exe` using the given environment. See the module docs.
///
/// # Errors
/// Same as [`locate`].
pub fn locate_with(explicit: Option<&Path>, env: &LocateEnv) -> Result<PathBuf> {
    if let Some(path) = explicit {
        // A relative path would depend on the engine's working directory.
        return if path.is_absolute() && path.is_file() {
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
    // An empty or relative entry (`.`, `bin`) resolves against the working
    // directory, which is not a place to run programs from.
    let dirs: Vec<PathBuf> = dirs.into_iter().filter(|dir| dir.is_absolute()).collect();
    for dir in &dirs {
        let candidate = dir.join("codex.exe");
        if candidate.is_file() {
            return Ok(candidate);
        }
        searched.push(candidate);
    }
    let shim_dirs = dirs
        .iter()
        .filter(|dir| SHIMS.iter().any(|shim| dir.join(shim).is_file()))
        .cloned()
        .chain(
            env.app_data
                .as_ref()
                .filter(|app_data| app_data.is_absolute())
                .map(|app_data| app_data.join("npm")),
        );
    for dir in shim_dirs {
        for candidate in package_binaries(&dir) {
            if candidate.is_file() {
                return Ok(candidate);
            }
            searched.push(candidate);
        }
    }
    Err(Error::NotFound {
        program: PROGRAM,
        searched,
    })
}

/// Where the npm package keeps the native binary, relative to the folder of
/// its shim.
fn package_binaries(shim_dir: &Path) -> [PathBuf; 3] {
    let modules = shim_dir.join("node_modules").join("@openai");
    let tail = |root: PathBuf| {
        root.join("vendor")
            .join(TRIPLE)
            .join("bin")
            .join("codex.exe")
    };
    [
        tail(
            modules
                .join("codex")
                .join("node_modules")
                .join("@openai")
                .join("codex-win32-x64"),
        ),
        tail(modules.join("codex-win32-x64")),
        tail(modules.join("codex")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    fn env_with_path(dirs: &[&Path]) -> LocateEnv {
        LocateEnv {
            path: Some(std::env::join_paths(dirs).unwrap()),
            app_data: None,
        }
    }

    #[test]
    fn the_native_binary_behind_an_npm_shim_should_be_found() {
        let root = tempfile::tempdir().unwrap();
        let npm = root.path().join("nodejs");
        touch(&npm.join("codex.cmd"));
        let exe = npm
            .join("node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor")
            .join(TRIPLE)
            .join("bin/codex.exe");
        touch(&exe);
        assert_eq!(locate_with(None, &env_with_path(&[&npm])).unwrap(), exe);
    }

    #[test]
    fn a_codex_exe_on_path_should_win_over_a_shim() {
        let root = tempfile::tempdir().unwrap();
        let npm = root.path().join("npm");
        touch(&npm.join("codex.cmd"));
        touch(
            &npm.join("node_modules/@openai/codex-win32-x64/vendor")
                .join(TRIPLE)
                .join("bin/codex.exe"),
        );
        let standalone = root.path().join("bin");
        touch(&standalone.join("codex.exe"));
        assert_eq!(
            locate_with(None, &env_with_path(&[&npm, &standalone])).unwrap(),
            standalone.join("codex.exe")
        );
    }

    #[test]
    fn the_default_npm_folder_should_be_searched_without_a_shim_on_path() {
        let root = tempfile::tempdir().unwrap();
        let exe = root
            .path()
            .join("npm/node_modules/@openai/codex/vendor")
            .join(TRIPLE)
            .join("bin/codex.exe");
        touch(&exe);
        let env = LocateEnv {
            path: None,
            app_data: Some(root.path().to_path_buf()),
        };
        assert_eq!(locate_with(None, &env).unwrap(), exe);
    }

    #[test]
    fn nothing_found_should_list_where_it_looked_and_a_wrong_explicit_path_should_fail() {
        let root = tempfile::tempdir().unwrap();
        let Err(Error::NotFound { searched, .. }) =
            locate_with(None, &env_with_path(&[root.path()]))
        else {
            panic!("found something");
        };
        assert_eq!(searched, [root.path().join("codex.exe")]);
        assert!(matches!(
            locate_with(Some(&root.path().join("nope.exe")), &LocateEnv::default()),
            Err(Error::ExplicitPathMissing(_))
        ));
    }
}
