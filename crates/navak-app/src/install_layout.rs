//! Where an installed copy of Navak keeps its files, as Velopack lays them out.
//!
//! `<root>\current\` holds the three executables, `<root>\Update.exe` is Velopack's
//! updater and `<root>\packages\` the full packages it keeps (the one Setup installed
//! from). A copy run from a build folder or `dist\` has no such layout: the installer
//! hooks then do nothing and the window cannot apply an update.

use std::path::{Path, PathBuf};

/// The folder Velopack keeps the running version in, under the install root.
const BIN_DIR_NAME: &str = "current";
/// Velopack's updater, next to `current`; its presence marks an installed layout.
const UPDATER: &str = "Update.exe";
/// Velopack's folder of full packages, next to `current`.
const PACKAGES_DIR_NAME: &str = "packages";

/// Folders of an installed copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// `<root>\current`: the executables, put on the user's `PATH`.
    pub bin_dir: PathBuf,
    /// The install root, `%LOCALAPPDATA%\<package id>`.
    pub root: PathBuf,
}

impl Layout {
    /// The layout around the executable at `exe`, if it is an installed one.
    pub fn detect(exe: &Path) -> Option<Self> {
        let bin_dir = exe.parent()?;
        let named_current = bin_dir
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(BIN_DIR_NAME));
        let root = bin_dir.parent()?;
        (named_current && root.join(UPDATER).is_file()).then(|| Self {
            bin_dir: bin_dir.to_path_buf(),
            root: root.to_path_buf(),
        })
    }

    /// The layout of the running executable, if it is an installed one.
    pub fn of_this_process() -> Option<Self> {
        std::env::current_exe()
            .ok()
            .and_then(|exe| Self::detect(&exe))
    }

    /// Velopack's updater.
    pub fn updater(&self) -> PathBuf {
        self.root.join(UPDATER)
    }

    /// Velopack's full packages.
    pub fn packages_dir(&self) -> PathBuf {
        self.root.join(PACKAGES_DIR_NAME)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_updater_and_packages_sit_in_the_root() {
        let layout = Layout {
            bin_dir: PathBuf::from(r"C:\u\Navak.Desktop\current"),
            root: PathBuf::from(r"C:\u\Navak.Desktop"),
        };
        assert_eq!(
            layout.updater(),
            Path::new(r"C:\u\Navak.Desktop\Update.exe")
        );
        assert_eq!(
            layout.packages_dir(),
            Path::new(r"C:\u\Navak.Desktop\packages")
        );
    }
}
