//! Where Navak keeps its files.
//!
//! Windows stores settings under `%APPDATA%\Navak` and local files under `%LOCALAPPDATA%\Navak`.
//! Linux uses the XDG configuration, data, state and runtime directories.
//! Setting `NAVAK_HOME` moves all paths under one directory, which keeps tests and
//! side-by-side development builds away from the real profile.

use std::path::{Path, PathBuf};

use crate::{Error, Result};

#[cfg(any(target_os = "linux", test))]
mod linux;

/// Environment variable that relocates every Navak directory under one root.
pub const HOME_OVERRIDE_ENV: &str = "NAVAK_HOME";

/// The set of directories one Navak installation uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    config_dir: PathBuf,
    data_dir: PathBuf,
    state_dir: PathBuf,
    runtime_dir: PathBuf,
}

impl Paths {
    /// Resolves the directories from the environment of the current process.
    ///
    /// # Errors
    /// Returns [`Error::MissingEnv`] when a required profile directory cannot be resolved.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|name| std::env::var_os(name).map(PathBuf::from))
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<PathBuf>) -> Result<Self> {
        let directory = |name: &str| lookup(name).filter(|path| !path.as_os_str().is_empty());
        if let Some(home) = directory(HOME_OVERRIDE_ENV) {
            return Ok(Self::under(&home));
        }
        #[cfg(target_os = "linux")]
        {
            linux::resolve(directory)
        }
        #[cfg(target_os = "macos")]
        {
            let home = directory("HOME")
                .filter(|p| p.is_absolute())
                .ok_or(Error::MissingEnv("HOME"))?;
            Ok(Self::macos_profile(&home))
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let roaming = directory("APPDATA").ok_or(Error::MissingEnv("APPDATA"))?;
            let local = directory("LOCALAPPDATA").ok_or(Error::MissingEnv("LOCALAPPDATA"))?;
            Ok(Self::with_local_data(
                roaming.join("Navak"),
                local.join("Navak"),
            ))
        }
    }

    /// Resolves the macOS login-session layout from its home directory.
    #[cfg(target_os = "macos")]
    pub fn macos_profile(home: &Path) -> Self {
        Self::under(&home.join("Library/Application Support/Navak"))
    }

    /// Places every directory under `root`. Used by tests and by `NAVAK_HOME`.
    ///
    /// A relative `root` is taken from the current directory now: paths the
    /// engine hands to clients (pictures, attachments) must be absolute, and
    /// a client runs in a directory of its own.
    pub fn under(root: &Path) -> Self {
        // `absolute` fails only for an empty path or without a current directory.
        let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        Self::with_local_data(root.join("config"), root.join("data"))
    }

    fn with_local_data(config_dir: PathBuf, data_dir: PathBuf) -> Self {
        Self {
            config_dir,
            state_dir: data_dir.clone(),
            runtime_dir: data_dir.join("run"),
            data_dir,
        }
    }

    /// Directory that holds user-editable settings.
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// Full path of the settings file.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// Directory for databases, indexes and other machine-local state.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The private Codex folder for one session on a Responses provider. The same
    /// session keeps its local history across restarts and confirmed account changes.
    pub fn responses_home(&self, session: &crate::model::SessionId) -> PathBuf {
        use sha2::{Digest as _, Sha256};
        let digest = Sha256::digest(session.as_str().as_bytes());
        self.data_dir
            .join("provider-sessions")
            .join(format!("{digest:x}"))
    }

    /// Directory for rotating log files.
    pub fn logs_dir(&self) -> PathBuf {
        self.state_dir.join("logs")
    }

    /// The MCP gateway configuration, `mcp.toml`, next to the settings file.
    pub fn mcp_config_file(&self) -> PathBuf {
        self.config_dir.join("mcp.toml")
    }

    /// Cached tool catalogs of the MCP servers, one file per server.
    pub fn mcp_catalog_dir(&self) -> PathBuf {
        self.data_dir.join("mcp").join("catalog")
    }

    /// The MCP call log (`calls.ndjson` and its rotated predecessor).
    pub fn mcp_call_log_dir(&self) -> PathBuf {
        self.state_dir.join("mcp").join("calls")
    }

    /// Files that live only as long as one engine run, such as the per-process
    /// MCP client configurations. The engine empties it on start.
    pub fn runtime_dir(&self) -> PathBuf {
        self.runtime_dir.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_home_should_give_absolute_directories() {
        let paths = Paths::under(Path::new("relative-home"));

        assert!(
            paths.data_dir().is_absolute() && paths.config_dir().is_absolute(),
            "a relative home gave relative directories: {paths:?}"
        );
    }

    #[test]
    fn under_should_keep_config_and_data_apart() {
        let paths = Paths::under(Path::new("root"));

        assert_ne!(paths.config_dir(), paths.data_dir());
    }

    #[test]
    fn config_file_should_live_in_config_dir() {
        let root = std::env::temp_dir().join("navak-paths");
        let paths = Paths::under(&root);

        assert_eq!(paths.config_file(), root.join("config").join("config.toml"));
    }

    #[test]
    fn override_keeps_the_portable_layout_before_any_profile_lookup() -> Result<()> {
        let root = std::env::temp_dir().join("navak-override");
        let paths = Paths::from_lookup(|name| {
            assert_eq!(name, HOME_OVERRIDE_ENV);
            Some(root.clone())
        })?;

        assert_eq!(paths.config_dir(), root.join("config"));
        assert_eq!(paths.data_dir(), root.join("data"));
        assert_eq!(paths.logs_dir(), root.join("data/logs"));
        assert_eq!(paths.runtime_dir(), root.join("data/run"));
        assert_eq!(paths.mcp_call_log_dir(), root.join("data/mcp/calls"));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_profile_uses_xdg_when_the_override_is_empty() -> Result<()> {
        let home = std::env::temp_dir().join("linux-profile");
        let paths = Paths::from_lookup(|name| match name {
            HOME_OVERRIDE_ENV => Some(PathBuf::new()),
            "HOME" => Some(home.clone()),
            _ => None,
        })?;

        assert_eq!(paths.config_dir(), home.join(".config/navak"));
        assert_eq!(paths.runtime_dir(), home.join(".local/state/navak/run"));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn windows_profile_keeps_its_roaming_and_local_layout() -> Result<()> {
        let profile = std::env::temp_dir().join("windows-profile");
        let paths = Paths::from_lookup(|name| match name {
            "APPDATA" => Some(profile.join("Roaming")),
            "LOCALAPPDATA" => Some(profile.join("Local")),
            _ => None,
        })?;

        assert_eq!(paths.config_dir(), profile.join("Roaming/Navak"));
        assert_eq!(paths.data_dir(), profile.join("Local/Navak"));
        assert_eq!(paths.logs_dir(), profile.join("Local/Navak/logs"));
        assert_eq!(paths.runtime_dir(), profile.join("Local/Navak/run"));
        assert_eq!(
            paths.mcp_call_log_dir(),
            profile.join("Local/Navak/mcp/calls")
        );
        Ok(())
    }

    #[test]
    fn mcp_files_should_follow_config_and_data_dirs() {
        let paths = Paths::under(Path::new("root"));

        assert!(
            paths.mcp_config_file().starts_with(paths.config_dir())
                && paths.mcp_catalog_dir().starts_with(paths.data_dir())
                && paths.mcp_call_log_dir().starts_with(paths.data_dir())
                && paths.runtime_dir().starts_with(paths.data_dir())
        );
    }

    #[test]
    fn logs_dir_should_live_in_data_dir() {
        let paths = Paths::under(Path::new("root"));

        assert!(paths.logs_dir().starts_with(paths.data_dir()));
    }
}
