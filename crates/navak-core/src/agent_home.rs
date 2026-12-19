//! An agent CLI's own configuration folder, given to it in place of the user's.
//!
//! Claude Code reads its folder from `CLAUDE_CONFIG_DIR`, Codex from `CODEX_HOME`.
//! Each folder carries its own sign-in, settings and history. Without one the CLI
//! uses the user's own folders, as it does when run without Navak. Navak never reads
//! or copies what the CLI keeps in such a folder.

use std::path::Path;

use crate::model::AgentKind;

/// The environment variable that names an agent CLI's configuration folder.
/// An ACP agent has none Navak knows: a variable no agent reads.
pub fn config_dir_env(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => "CLAUDE_CONFIG_DIR",
        AgentKind::Codex => "CODEX_HOME",
        AgentKind::Other(_) => "NAVAK_AGENT_HOME",
    }
}

/// The `-c` override that keeps the sign-in of a Codex run with its own folder
/// (`auth.json` under `CODEX_HOME`) instead of the system's credential store, whose
/// entry would not follow the folder.
pub const CODEX_FILE_CREDENTIALS: &str = "cli_auth_credentials_store=\"file\"";

/// What a new Codex folder gets as its `config.toml`: the same setting as
/// [`CODEX_FILE_CREDENTIALS`], so `codex login` run with the folder stores the
/// sign-in there too.
pub const CODEX_HOME_CONFIG: &str = "# Written by Navak when the folder was made: the sign-in kept for this\n\
# folder stays in auth.json here, not in the system's credential store.\n\
cli_auth_credentials_store = \"file\"\n";

/// Makes the folder `dir` (and `root`, its parent) when missing; returns whether it
/// was made now. An existing folder must be a plain folder: a link there could hand
/// the CLI another sign-in. A new Codex folder gets [`CODEX_HOME_CONFIG`].
///
/// # Errors
/// Fails when a folder or the file cannot be made, or when something that is not a
/// plain folder is in the folder's place.
pub fn make_home(root: &Path, dir: &Path, agent: AgentKind) -> std::io::Result<bool> {
    std::fs::create_dir_all(root)?;
    let made = match std::fs::create_dir(dir) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            if !is_plain_dir(dir) {
                return Err(std::io::Error::other(
                    "something that is not a plain folder is in the folder's place",
                ));
            }
            false
        }
        Err(err) => return Err(err),
    };
    if made && agent == AgentKind::Codex {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join("config.toml"))?;
        file.write_all(CODEX_HOME_CONFIG.as_bytes())?;
    }
    Ok(made)
}

/// Whether `dir` is a folder that is neither a link nor a junction.
pub fn is_plain_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|meta| {
        // symlink_metadata describes the link itself. Windows also has non-symlink
        // reparse points (including junctions) that can redirect a profile.
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return false;
            }
        }
        meta.file_type().is_dir()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_codex_folder_keeps_its_sign_in_in_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("homes");
        let home = root.join("work");
        assert!(make_home(&root, &home, AgentKind::Codex).unwrap());
        let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
        assert!(config.contains("cli_auth_credentials_store = \"file\""));
        // A second call leaves the folder and its file alone.
        std::fs::write(home.join("config.toml"), "changed").unwrap();
        assert!(!make_home(&root, &home, AgentKind::Codex).unwrap());
        assert_eq!(
            std::fs::read_to_string(home.join("config.toml")).unwrap(),
            "changed"
        );
    }

    #[test]
    fn a_claude_folder_is_made_empty() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("homes");
        let home = root.join("work");
        assert!(make_home(&root, &home, AgentKind::Claude).unwrap());
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
        assert!(is_plain_dir(&home));
    }

    #[test]
    fn a_file_in_the_folder_place_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("homes");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("work"), "x").unwrap();
        assert!(make_home(&root, &root.join("work"), AgentKind::Claude).is_err());
        assert!(!is_plain_dir(&root.join("work")));
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_symlink_cannot_be_reused_as_a_home() {
        let temp = tempfile::tempdir().unwrap();
        let link = temp.path().join("profile");
        let target = temp.path().join("other");
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(!is_plain_dir(&link));
        assert!(make_home(temp.path(), &link, AgentKind::Codex).is_err());
        assert!(!target.join("config.toml").exists());
    }
}
