use super::{Error, PathBuf, Paths, Result};

pub(super) fn resolve(lookup: impl Fn(&str) -> Option<PathBuf>) -> Result<Paths> {
    let absolute = |name: &str| lookup(name).filter(|path| path.is_absolute());
    let home = absolute("HOME");
    let app_dir = |name, default| {
        absolute(name)
            .or_else(|| home.as_ref().map(|home| home.join(default)))
            .map(|base| base.join("navak"))
            .ok_or(Error::MissingEnv("HOME"))
    };

    let config_dir = app_dir("XDG_CONFIG_HOME", ".config")?;
    let data_dir = app_dir("XDG_DATA_HOME", ".local/share")?;
    let state_dir = app_dir("XDG_STATE_HOME", ".local/state")?;
    // Headless sessions can lack XDG_RUNTIME_DIR. Keep their run files separate from the database.
    let runtime_dir = match absolute("XDG_RUNTIME_DIR") {
        Some(base) => base.join("navak/run"),
        None => state_dir.join("run"),
    };
    Ok(Paths {
        config_dir,
        data_dir,
        state_dir,
        runtime_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_xdg_directories_work_without_home() -> Result<()> {
        let root = std::env::temp_dir().join("xdg-dirs");
        let paths = resolve(|name| match name {
            "XDG_CONFIG_HOME" => Some(root.join("settings")),
            "XDG_DATA_HOME" => Some(root.join("data")),
            "XDG_STATE_HOME" => Some(root.join("state")),
            "XDG_RUNTIME_DIR" => Some(root.join("runtime")),
            _ => None,
        })?;

        assert_eq!(paths.config_file(), root.join("settings/navak/config.toml"));
        assert_eq!(paths.data_dir(), root.join("data/navak"));
        assert_eq!(paths.mcp_catalog_dir(), root.join("data/navak/mcp/catalog"));
        assert_eq!(paths.logs_dir(), root.join("state/navak/logs"));
        assert_eq!(paths.mcp_call_log_dir(), root.join("state/navak/mcp/calls"));
        assert_eq!(paths.runtime_dir(), root.join("runtime/navak/run"));
        Ok(())
    }

    #[test]
    fn unset_empty_and_relative_xdg_directories_fall_back_to_home() -> Result<()> {
        let home = std::env::temp_dir().join("xdg-defaults");
        for value in [None, Some(""), Some("relative")] {
            let paths = resolve(|name| match name {
                "HOME" => Some(home.clone()),
                _ => value.map(PathBuf::from),
            })?;

            assert_eq!(paths.config_dir(), home.join(".config/navak"));
            assert_eq!(paths.data_dir(), home.join(".local/share/navak"));
            assert_eq!(paths.logs_dir(), home.join(".local/state/navak/logs"));
            assert_eq!(paths.runtime_dir(), home.join(".local/state/navak/run"));
        }
        Ok(())
    }

    #[test]
    fn a_missing_runtime_directory_uses_the_configured_state_root() -> Result<()> {
        let root = std::env::temp_dir().join("xdg-state");
        let paths = resolve(|name| match name {
            "HOME" => Some(root.join("home")),
            "XDG_STATE_HOME" => Some(root.join("state")),
            _ => None,
        })?;

        assert_eq!(paths.runtime_dir(), root.join("state/navak/run"));
        Ok(())
    }

    #[test]
    fn a_fallback_requires_an_absolute_home() {
        for home in [None, Some("relative")] {
            let paths = resolve(|name| match name {
                "HOME" => home.map(PathBuf::from),
                _ => None,
            });
            assert!(matches!(paths, Err(Error::MissingEnv("HOME"))));
        }
    }
}
