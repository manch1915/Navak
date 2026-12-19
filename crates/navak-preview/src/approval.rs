//! "A new or changed command runs only after a person approved it."
//!
//! A launch file comes with the repository, so its command is code from whoever wrote the
//! repository. The [`Fingerprint`] covers everything that decides what runs: the program, its
//! arguments, the working directory and the environment. The port is left out on purpose:
//! moving to a free port runs nothing new.
//!
//! The supervisor checks the [`ApprovalStore`] before every start and, for a fingerprint the
//! owner has not approved, returns an [`ApprovalRequest`] and starts nothing. The request is
//! what the approval card shows. Recording an approval is a separate call that only the
//! owner's answer should reach; nothing in this crate makes it on its own.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use crate::config::{ServerCommand, ServerConfig};

/// SHA-256 of a server's command, working directory and environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    /// The fingerprint of `server` in the project at `root`; `None` for an entry that only
    /// attaches to a running server and so runs nothing.
    pub fn of(server: &ServerConfig, root: &Path) -> Option<Self> {
        let command = server.command.as_ref()?;
        let mut hash = Sha256::new();
        let mut field = |bytes: &[u8]| {
            // Length first, so that ["ab", "c"] and ["a", "bc"] differ.
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        };
        field(b"skiff-preview/command/1");
        field(command.program.as_bytes());
        field(&(command.args.len() as u64).to_le_bytes());
        for arg in &command.args {
            field(arg.as_bytes());
        }
        field(relative_cwd(&server.cwd, root).as_bytes());
        field(&(server.env.len() as u64).to_le_bytes());
        for (key, value) in &server.env {
            field(key.as_bytes());
            field(value.as_bytes());
        }
        Some(Self(hash.finalize().into()))
    }

    /// Lower-case hex.
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// `cwd` relative to `root` with `/` separators, so the fingerprint does not change when the
/// project folder moves.
fn relative_cwd(cwd: &Path, root: &Path) -> String {
    let relative = cwd.strip_prefix(root).unwrap_or(cwd);
    relative.to_string_lossy().replace('\\', "/")
}

/// What the approval card shows before a command runs for the first time.
#[derive(Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// The project.
    pub project: PathBuf,
    /// The configuration file the command comes from.
    pub source_file: PathBuf,
    /// The entry's name.
    pub server: String,
    /// The configured command with credential values masked for display.
    pub command: ServerCommand,
    /// The command as one line.
    pub command_line: String,
    /// Working directory.
    pub cwd: PathBuf,
    /// Environment variables, values masked where they look secret or sit under a secret
    /// name.
    pub env: Vec<(String, String)>,
    /// What the owner approves.
    pub fingerprint: Fingerprint,
    /// `true` when another command of the same entry was approved before: the card says
    /// "the command changed" rather than "new command".
    pub changed: bool,
}

impl fmt::Debug for ApprovalRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalRequest")
            .field("fingerprint", &self.fingerprint)
            .field("changed", &self.changed)
            .finish_non_exhaustive()
    }
}

impl ApprovalRequest {
    /// The request for `server`, or `None` when it runs nothing.
    pub fn new(
        project: &Path,
        source_file: &Path,
        server: &ServerConfig,
        redactor: &dyn crate::logbuf::PreviewMask,
        changed: bool,
    ) -> Option<Self> {
        let raw_command = server.command.as_ref()?;
        let mut command = ServerCommand {
            program: redactor.mask_text(&raw_command.program),
            args: raw_command
                .args
                .iter()
                .map(|arg| redactor.mask_text(arg))
                .collect(),
        };
        for (index, value) in raw_command.credential_arguments() {
            let arg = &raw_command.args[index];
            command.args[index] =
                format!("{}***", redactor.mask_text(&arg[..arg.len() - value.len()]));
        }
        let fingerprint = Fingerprint::of(server, project)?;
        let env = server
            .env
            .iter()
            .map(|(key, value)| {
                let shown = if navak_redact::is_secret_key(key) {
                    "***".to_owned()
                } else {
                    redactor.mask_text(value)
                };
                (key.clone(), shown)
            })
            .collect();
        Some(Self {
            project: project.to_path_buf(),
            source_file: source_file.to_path_buf(),
            server: server.name.clone(),
            command_line: command.display(),
            command,
            cwd: server.cwd.clone(),
            env,
            fingerprint,
            changed,
        })
    }
}

/// Approved fingerprints. The engine keeps them in its database; tests use
/// [`MemoryApprovals`].
pub trait ApprovalStore: Send + Sync {
    /// Whether the owner approved `fingerprint` for `server` of `project`.
    fn is_approved(&self, project: &Path, server: &str, fingerprint: &Fingerprint) -> bool;

    /// Whether any command of `server` of `project` was ever approved.
    fn any_approved(&self, project: &Path, server: &str) -> bool;

    /// Records the owner's approval. Call only from the owner's answer to an
    /// [`ApprovalRequest`].
    fn approve(&self, project: &Path, server: &str, fingerprint: &Fingerprint);
}

/// Approvals kept in memory for the life of the process.
#[derive(Debug, Default)]
pub struct MemoryApprovals {
    approved: Mutex<HashSet<(String, String, Fingerprint)>>,
}

impl MemoryApprovals {
    /// No approvals.
    pub fn new() -> Self {
        Self::default()
    }

    fn key(project: &Path, server: &str) -> (String, String) {
        (project_key(project), server.to_owned())
    }
}

impl ApprovalStore for MemoryApprovals {
    fn is_approved(&self, project: &Path, server: &str, fingerprint: &Fingerprint) -> bool {
        let (project, server) = Self::key(project, server);
        self.approved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&(project, server, *fingerprint))
    }

    fn any_approved(&self, project: &Path, server: &str) -> bool {
        let (project, server) = Self::key(project, server);
        self.approved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|(p, s, _)| *p == project && *s == server)
    }

    fn approve(&self, project: &Path, server: &str, fingerprint: &Fingerprint) {
        let (project, server) = Self::key(project, server);
        self.approved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((project, server, *fingerprint));
    }
}

/// Identity of the exact stored project root, including case and separators.
pub fn project_key(project: &Path) -> String {
    let digest = Sha256::digest(project.as_os_str().as_encoded_bytes());
    format!("{digest:x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AutoPort;
    use std::collections::BTreeMap;

    fn server(args: &[&str]) -> ServerConfig {
        ServerConfig {
            name: "web".into(),
            command: Some(ServerCommand {
                program: "npm".into(),
                args: args.iter().map(|a| (*a).to_owned()).collect(),
            }),
            cwd: PathBuf::from(r"C:\p\apps\web"),
            env: BTreeMap::new(),
            port: 3000,
            auto_port: AutoPort::Unset,
            url: None,
            ready: None,
        }
    }

    #[test]
    fn every_part_of_the_command_changes_the_fingerprint() {
        let root = Path::new(r"C:\p");
        let base = Fingerprint::of(&server(&["run", "dev"]), root).unwrap();
        assert_eq!(
            base,
            Fingerprint::of(&server(&["run", "dev"]), root).unwrap()
        );
        assert_ne!(
            base,
            Fingerprint::of(&server(&["run", "build"]), root).unwrap()
        );
        assert_ne!(base, Fingerprint::of(&server(&["rundev"]), root).unwrap());
        assert_ne!(
            base,
            Fingerprint::of(&server(&["run", "dev", ""]), root).unwrap()
        );
        let mut other = server(&["run", "dev"]);
        other.command.as_mut().unwrap().program = "yarn".into();
        assert_ne!(base, Fingerprint::of(&other, root).unwrap());
        let mut other = server(&["run", "dev"]);
        other.cwd = PathBuf::from(r"C:\p");
        assert_ne!(base, Fingerprint::of(&other, root).unwrap());
        let mut other = server(&["run", "dev"]);
        other
            .env
            .insert("NODE_OPTIONS".into(), "--require evil.js".into());
        assert_ne!(base, Fingerprint::of(&other, root).unwrap());
        // The port runs nothing new.
        let mut other = server(&["run", "dev"]);
        other.port = 4000;
        assert_eq!(base, Fingerprint::of(&other, root).unwrap());
    }

    #[test]
    fn the_fingerprint_survives_moving_the_project() {
        let mut moved = server(&["run", "dev"]);
        moved.cwd = PathBuf::from(r"D:\moved\apps\web");
        assert_eq!(
            Fingerprint::of(&server(&["run", "dev"]), Path::new(r"C:\p")),
            Fingerprint::of(&moved, Path::new(r"D:\moved"))
        );
    }

    #[test]
    fn the_request_masks_secret_env_values() {
        let rules = navak_redact::Rules::builtin().unwrap();
        let redactor = navak_redact::Redactor::new(
            rules,
            navak_redact::KnownSecrets::default(),
            navak_redact::Lang::En,
        );
        let mut config = server(&["run", "dev", "test-argument"]);
        config
            .env
            .insert("SESSION_TOKEN".into(), "plain-looking".into());
        config.env.insert("NODE_ENV".into(), "development".into());
        let request =
            ApprovalRequest::new(Path::new(r"C:\p"), Path::new("f"), &config, &redactor, true)
                .unwrap();
        assert_eq!(request.command_line, "npm run dev test-argument");
        assert!(!format!("{request:?}").contains("test-argument"));
        assert!(request.changed);
        assert_eq!(
            request.env,
            [
                ("NODE_ENV".to_owned(), "development".to_owned()),
                ("SESSION_TOKEN".to_owned(), "***".to_owned())
            ]
        );
    }

    #[test]
    fn approvals_are_per_project_server_and_fingerprint() {
        let store = MemoryApprovals::new();
        let fp = Fingerprint([1; 32]);
        assert!(!store.any_approved(Path::new(r"C:\P"), "web"));
        store.approve(Path::new(r"C:\P"), "web", &fp);
        assert!(store.is_approved(Path::new(r"C:\P"), "web", &fp));
        assert!(!store.is_approved(Path::new(r"C:\p"), "web", &fp));
        assert!(!store.is_approved(Path::new(r"c:/p/"), "web", &fp));
        assert!(!store.is_approved(Path::new(r"C:\P"), "api", &fp));
        assert!(!store.is_approved(Path::new(r"C:\Q"), "web", &fp));
        assert!(!store.is_approved(Path::new(r"C:\P"), "web", &Fingerprint([2; 32])));
        assert!(store.any_approved(Path::new(r"C:\P"), "web"));
    }
}
