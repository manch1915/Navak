//! Starting the engine when nobody listens on its pipe.

use std::path::PathBuf;

/// Starts the engine; the bridge calls it at most once per outage.
pub type Launcher = Box<dyn FnMut() -> Result<u32, LaunchError> + Send>;

/// Why the engine could not be started.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// The window's own path is unknown, so the engine cannot be found.
    #[error("cannot find this program's path: {0}")]
    OwnPath(#[source] std::io::Error),
    /// No engine is installed next to the window.
    #[error("the engine is not installed next to the window: {} does not exist", .0.display())]
    Missing(PathBuf),
    /// Creating the process failed.
    #[error("starting {}: {source}", path.display())]
    Spawn {
        /// The engine executable.
        path: PathBuf,
        /// The operating-system error.
        source: navak_win::Error,
    },
}

/// Starts `navak-engine.exe` from the window's own folder, the same way
/// `navak engine start` does (`navak_win::spawn_detached`): no console, no
/// inherited handles, outside the window's job, so it outlives the window.
/// The environment, `NAVAK_HOME` and `NAVAK_PIPE` included, is inherited.
pub fn engine_launcher() -> Launcher {
    Box::new(|| {
        let path = std::env::current_exe()
            .map_err(LaunchError::OwnPath)?
            .with_file_name("navak-engine.exe");
        if !path.is_file() {
            return Err(LaunchError::Missing(path));
        }
        navak_win::spawn_detached(&path, &[], None)
            .map_err(|source| LaunchError::Spawn { path, source })
    })
}
