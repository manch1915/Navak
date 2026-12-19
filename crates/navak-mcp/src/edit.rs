//! Changes to `mcp.toml` made from a client rather than by hand: one server or one profile at
//! a time, checked, and written so that neither a crash nor a hand edit made meanwhile loses
//! anything.
//!
//! - **Checked.** A server definition is data from the owner, but it decides which program
//!   Navak starts, so it gets the same checks an import does: arguments, URLs, environment
//!   values and headers that look like credentials are refused (they belong in the secret
//!   store, named by `secret_env` / `secret_headers`), names are restricted, a working folder
//!   must be an absolute path to an existing folder.
//! - **Atomic.** The new text goes to `mcp.toml.tmp`, is flushed to disk, and is renamed over
//!   the old file. The previous file is copied to `mcp.toml.bak` first. A failure at any
//!   step leaves the old file as it was.
//! - **No lost hand edits.** A change names the [`ConfigFingerprint`] of the file it was based
//!   on; if the file on disk is something else by the time it would be written, the write is
//!   refused with [`Error::FileChanged`] and nothing is touched. The caller reloads (which
//!   shows the hand edit) and repeats the change.

use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use navak_core::mcp::{
    ALL_PROFILE, ConfigError, McpConfig, Profile, ServerName, ServerSpec, Transport,
};

use crate::import::{credential_warnings, url_warning};
use crate::{Error, Result};

/// Longest profile name, like a server name.
const MAX_PROFILE_NAME_LEN: usize = 64;
/// Longest accepted command, argument, URL, header or environment value.
const MAX_VALUE_LEN: usize = 8 * 1024;
/// Most arguments, environment variables or headers of one server.
const MAX_ITEMS: usize = 256;
/// Words in an environment variable or header name that say its value is a credential.
const SECRET_NAME_WORDS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "api_key",
    "api-key",
    "apikey",
    "private_key",
    "private-key",
    "credential",
];
/// Header names that always carry credentials.
const SECRET_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "x-api-key",
];
/// Value prefixes of well-known access tokens.
const TOKEN_PREFIXES: &[&str] = &["ghp_", "github_pat_", "sk-", "xoxb-", "xoxp-", "glpat-"];

/// What a configuration file held when it was read: the SHA-256 of its bytes, or `absent`.
///
/// Carries no content, so it may be shown and sent anywhere.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ConfigFingerprint(String);

impl ConfigFingerprint {
    /// The fingerprint of a file that does not exist.
    pub fn absent() -> Self {
        Self("absent".to_owned())
    }

    /// The fingerprint of these file bytes.
    pub fn of_bytes(bytes: &[u8]) -> Self {
        use sha2::{Digest as _, Sha256};
        Self(
            Sha256::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        )
    }

    /// A fingerprint a client sent back.
    pub fn from_text(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The fingerprint as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ConfigFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ConfigFingerprint({})",
            self.0.get(..12).unwrap_or(&self.0)
        )
    }
}

impl fmt::Display for ConfigFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The fingerprint of the file at `path` now.
///
/// # Errors
///
/// [`Error::File`] if it exists but cannot be read.
pub fn fingerprint_file(path: &Path) -> Result<ConfigFingerprint> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(ConfigFingerprint::of_bytes(&bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(ConfigFingerprint::absent()),
        Err(source) => Err(Error::File {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Reads and validates the configuration together with the fingerprint of exactly the bytes
/// that were parsed. A missing file is an empty configuration.
///
/// # Errors
///
/// As [`load_config`](crate::load_config).
pub fn read_config_file(path: &Path) -> Result<(McpConfig, ConfigFingerprint)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok((McpConfig::default(), ConfigFingerprint::absent()));
        }
        Err(source) => {
            return Err(Error::File {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let fingerprint = ConfigFingerprint::of_bytes(&bytes);
    let text = String::from_utf8(bytes).map_err(|_| Error::Parse {
        path: path.to_path_buf(),
        message: "the file is not UTF-8 text".to_owned(),
    })?;
    let config = crate::parse_config(&text).map_err(|message| Error::Parse {
        path: path.to_path_buf(),
        message,
    })?;
    config.validate()?;
    Ok((config, fingerprint))
}

/// The backup of the previous file, next to it.
pub fn backup_path(path: &Path) -> PathBuf {
    sibling(path, ".bak")
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Writes `config` over the file at `path` if the file is still what `expected` says, keeping
/// the previous file as [`backup_path`]. Returns the fingerprint of the new file.
///
/// # Errors
///
/// - [`Error::Config`] if `config` is inconsistent; nothing is written.
/// - [`Error::FileChanged`] if the file is no longer what `expected` says; nothing is written.
/// - [`Error::File`] if a step fails; the old file is left as it was.
pub fn write_config_file(
    path: &Path,
    config: &McpConfig,
    expected: &ConfigFingerprint,
) -> Result<ConfigFingerprint> {
    config.validate()?;
    let text = toml::to_string_pretty(config).map_err(|err| Error::Parse {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;
    let file_error = |source| Error::File {
        path: path.to_path_buf(),
        source,
    };
    if fingerprint_file(path)? != *expected {
        return Err(Error::FileChanged(path.to_path_buf()));
    }
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(file_error)?;
    }
    let tmp = sibling(path, ".tmp");
    let written = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        // On disk before the rename makes it the file: a crash then leaves old or new, whole.
        file.sync_all()
    })();
    if let Err(source) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(file_error(source));
    }
    if *expected != ConfigFingerprint::absent()
        && let Err(source) = std::fs::copy(path, backup_path(path))
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(file_error(source));
    }
    if let Err(source) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(file_error(source));
    }
    Ok(ConfigFingerprint::of_bytes(text.as_bytes()))
}

/// Puts the [`backup_path`] of `path` back in its place the way [`write_config_file`] writes:
/// through a flushed temporary file renamed over it, so a crash leaves one whole file, never
/// a half-copied one.
///
/// # Errors
///
/// [`Error::File`] if the backup cannot be read or a step fails; `path` is left as it was.
pub fn restore_backup(path: &Path) -> Result<()> {
    let file_error = |source| Error::File {
        path: path.to_path_buf(),
        source,
    };
    let bytes = std::fs::read(backup_path(path)).map_err(file_error)?;
    let tmp = sibling(path, ".tmp");
    let written = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()
    })();
    if let Err(source) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(file_error(source));
    }
    if let Err(source) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(file_error(source));
    }
    Ok(())
}

/// The fingerprint of the program a server runs: the SHA-256 of its whole transport (command,
/// arguments, working folder, environment names and values, secret names, URL, headers).
/// Policy and timeouts are not part of it. Carries no content.
pub fn program_fingerprint(spec: &ServerSpec) -> String {
    let identity = crate::spec::identity_hash(spec);
    match &spec.transport {
        navak_core::mcp::Transport::Stdio { .. } => {
            format!("{identity}+{}", crate::spec::program_content(spec))
        }
        navak_core::mcp::Transport::Http { .. } => identity,
    }
}

/// Whether `fingerprint` is of the form [`program_fingerprint`] gave before it covered the
/// files a server runs, and names the same setup as `spec` has now.
pub fn is_setup_only_fingerprint_of(fingerprint: &str, spec: &ServerSpec) -> bool {
    !fingerprint.contains('+')
        && matches!(spec.transport, navak_core::mcp::Transport::Stdio { .. })
        && fingerprint == crate::spec::identity_hash(spec)
}

/// One change to the configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigEdit {
    /// A new server; its name must be free.
    AddServer(ServerSpec),
    /// Replaces the definition of an existing server of the same name, in place.
    UpdateServer(ServerSpec),
    /// Removes a server that no profile names.
    RemoveServer(ServerName),
    /// Creates a profile or replaces the one of the same name.
    SetProfile(Profile),
    /// Removes a profile.
    RemoveProfile(String),
}

/// Applies `edit` to `config` after checking it. On error `config` is unchanged.
///
/// Removing a server that a profile names is refused rather than cascaded: a cascade would
/// silently shrink the owner's profiles. Remove it from the profiles first.
///
/// # Errors
///
/// - [`Error::Edit`] for a definition or name that is not accepted.
/// - [`Error::EditConflict`] for a duplicate name or a server still in a profile.
/// - [`Error::UnknownServer`] / [`Error::Config`] (`UnknownProfile`) for a missing target.
/// - [`Error::Config`] if the result would be inconsistent.
pub fn apply_edit(config: &mut McpConfig, edit: &ConfigEdit) -> Result<()> {
    let mut next = config.clone();
    match edit {
        ConfigEdit::AddServer(spec) => {
            check_server_spec(spec)?;
            if next.servers.iter().any(|known| known.name == spec.name) {
                return Err(Error::EditConflict(format!(
                    "a server named {} already exists; change it instead of adding it",
                    spec.name
                )));
            }
            next.servers.push(spec.clone());
        }
        ConfigEdit::UpdateServer(spec) => {
            check_server_spec(spec)?;
            let known = next
                .servers
                .iter_mut()
                .find(|known| known.name == spec.name)
                .ok_or_else(|| Error::UnknownServer(spec.name.clone()))?;
            *known = spec.clone();
        }
        ConfigEdit::RemoveServer(name) => {
            if !next.servers.iter().any(|known| known.name == *name) {
                return Err(Error::UnknownServer(name.clone()));
            }
            let using: Vec<&str> = next
                .profiles
                .iter()
                .filter(|profile| profile.servers.contains(name))
                .map(|profile| profile.name.as_str())
                .collect();
            if !using.is_empty() {
                return Err(Error::EditConflict(format!(
                    "server {name} is in profile(s) {}; take it out of them first",
                    using.join(", ")
                )));
            }
            next.servers.retain(|known| known.name != *name);
        }
        ConfigEdit::SetProfile(profile) => {
            check_profile_name(&profile.name)?;
            let mut seen = std::collections::BTreeSet::new();
            if let Some(twice) = profile.servers.iter().find(|name| !seen.insert(*name)) {
                return Err(Error::Edit(format!(
                    "profile {:?} lists server {twice} twice",
                    profile.name
                )));
            }
            match next
                .profiles
                .iter_mut()
                .find(|known| known.name == profile.name)
            {
                Some(known) => *known = profile.clone(),
                None => next.profiles.push(profile.clone()),
            }
        }
        ConfigEdit::RemoveProfile(name) => {
            if !next.profiles.iter().any(|known| known.name == *name) {
                return Err(Error::Config(ConfigError::UnknownProfile(name.clone())));
            }
            next.profiles.retain(|known| known.name != *name);
        }
    }
    next.validate()?;
    *config = next;
    Ok(())
}

/// Checks a profile name: like a server name, `[a-z0-9_-]`, 1 to 64 characters, and not the
/// built-in `all`.
///
/// # Errors
///
/// [`Error::Edit`] naming what is wrong.
pub fn check_profile_name(name: &str) -> Result<()> {
    if name == ALL_PROFILE {
        return Err(Error::Edit(format!(
            "{ALL_PROFILE:?} is the built-in profile of every enabled server and cannot be defined"
        )));
    }
    if name.is_empty() || name.len() > MAX_PROFILE_NAME_LEN {
        return Err(Error::Edit(format!(
            "a profile name has 1 to {MAX_PROFILE_NAME_LEN} characters"
        )));
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-'))
    {
        return Err(Error::Edit(format!(
            "a profile name may contain only a-z, 0-9, '_' and '-', found {bad:?}"
        )));
    }
    Ok(())
}

/// Checks a server definition before it is written.
///
/// # Errors
///
/// [`Error::Edit`] naming the first problem. Values never appear in the message, only their
/// position or name.
pub fn check_server_spec(spec: &ServerSpec) -> Result<()> {
    let name = &spec.name;
    let refuse = |what: String| Err(Error::Edit(format!("server {name}: {what}")));
    match &spec.transport {
        Transport::Stdio {
            command,
            args,
            cwd,
            env,
            secret_env,
        } => {
            if command.trim().is_empty() {
                return refuse("the command is empty".to_owned());
            }
            if !plain_value(command) {
                return refuse("the command has control characters or is too long".to_owned());
            }
            if args.len() > MAX_ITEMS || env.len() > MAX_ITEMS || secret_env.len() > MAX_ITEMS {
                return refuse(format!("more than {MAX_ITEMS} arguments or variables"));
            }
            if let Some(index) = args.iter().position(|arg| !plain_value(arg)) {
                return refuse(format!(
                    "argument {} has control characters or is too long",
                    index + 1
                ));
            }
            if let Some(warning) = credential_warnings(name, args).into_iter().next() {
                return Err(Error::Edit(warning));
            }
            if let Some(cwd) = cwd {
                if !cwd.is_absolute() {
                    return refuse("the working folder must be an absolute path".to_owned());
                }
                if !cwd.is_dir() {
                    return refuse("the working folder does not exist".to_owned());
                }
            }
            for (key, value) in env {
                check_variable_name(name, key)?;
                if !plain_value(value) {
                    return refuse(format!(
                        "the value of {key} has control characters or is too long"
                    ));
                }
                if names_a_secret(key) || looks_like_token(value) {
                    return refuse(format!(
                        "{key} looks like a credential; list it in secret_env and set its value \
                         with mcp.secret.set instead"
                    ));
                }
            }
            check_secret_names(name, secret_env, |secret| env.contains_key(secret))?;
        }
        Transport::Http {
            url,
            headers,
            secret_headers,
        } => {
            let lower = url.to_ascii_lowercase();
            if !(lower.starts_with("http://") || lower.starts_with("https://"))
                || !plain_value(url)
                || url.chars().any(char::is_whitespace)
            {
                return refuse("the URL must be an http:// or https:// address".to_owned());
            }
            if let Some(warning) = url_warning(name, url) {
                return Err(Error::Edit(warning));
            }
            if headers.len() > MAX_ITEMS || secret_headers.len() > MAX_ITEMS {
                return refuse(format!("more than {MAX_ITEMS} headers"));
            }
            for (key, value) in headers {
                check_header_name(name, key)?;
                if !plain_value(value) {
                    return refuse(format!(
                        "the value of header {key} has control characters or is too long"
                    ));
                }
                let lower = key.to_ascii_lowercase();
                if SECRET_HEADERS.contains(&lower.as_str())
                    || names_a_secret(key)
                    || looks_like_token(value)
                {
                    return refuse(format!(
                        "header {key} looks like a credential; list it in secret_headers and set \
                         its value with mcp.secret.set instead"
                    ));
                }
            }
            for secret in secret_headers {
                check_header_name(name, secret)?;
            }
            check_secret_names(name, secret_headers, |secret| {
                headers.keys().any(|key| key.eq_ignore_ascii_case(secret))
            })?;
        }
    }
    Ok(())
}

fn check_secret_names(
    server: &ServerName,
    secrets: &[String],
    also_plain: impl Fn(&str) -> bool,
) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for secret in secrets {
        check_variable_name(server, secret)?;
        if !seen.insert(secret.to_ascii_lowercase()) {
            return Err(Error::Edit(format!(
                "server {server}: secret {secret} is listed twice"
            )));
        }
        if also_plain(secret) {
            return Err(Error::Edit(format!(
                "server {server}: {secret} is both a plain value and a secret"
            )));
        }
    }
    Ok(())
}

/// An environment variable name, also used as a credential name: no separators, spaces or
/// control characters.
fn check_variable_name(server: &ServerName, key: &str) -> Result<()> {
    if key.is_empty()
        || key.len() > 128
        || key
            .chars()
            .any(|c| c == '/' || c == '\\' || c == '=' || c.is_control() || c.is_whitespace())
    {
        let shown: String = key.chars().filter(|c| !c.is_control()).take(40).collect();
        return Err(Error::Edit(format!(
            "server {server}: {shown:?} is not a valid variable name"
        )));
    }
    Ok(())
}

fn check_header_name(server: &ServerName, key: &str) -> Result<()> {
    if key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    {
        let shown: String = key.chars().filter(|c| !c.is_control()).take(40).collect();
        return Err(Error::Edit(format!(
            "server {server}: {shown:?} is not a valid header name"
        )));
    }
    Ok(())
}

fn plain_value(value: &str) -> bool {
    value.len() <= MAX_VALUE_LEN && !value.chars().any(char::is_control)
}

pub(crate) fn names_a_secret(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_NAME_WORDS.iter().any(|word| lower.contains(word))
}

pub(crate) fn looks_like_token(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    TOKEN_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn stdio(name: &str, args: &[&str]) -> ServerSpec {
        ServerSpec::new(
            ServerName::new(name).unwrap(),
            Transport::Stdio {
                command: "fake-mcp".into(),
                args: args.iter().map(|a| (*a).to_owned()).collect(),
                cwd: None,
                env: BTreeMap::new(),
                secret_env: Vec::new(),
            },
        )
    }

    fn profile(name: &str, servers: &[&str]) -> Profile {
        Profile {
            name: name.into(),
            servers: servers
                .iter()
                .map(|s| ServerName::new(*s).unwrap())
                .collect(),
        }
    }

    fn base() -> McpConfig {
        McpConfig {
            servers: vec![stdio("a", &[]), stdio("b", &[])],
            profiles: vec![profile("p", &["a"])],
        }
    }

    #[test]
    fn edits_should_add_update_and_remove_with_clear_refusals() {
        let mut config = base();
        apply_edit(&mut config, &ConfigEdit::AddServer(stdio("c", &["--x"]))).unwrap();
        let duplicate = apply_edit(&mut config, &ConfigEdit::AddServer(stdio("c", &[])));
        apply_edit(&mut config, &ConfigEdit::UpdateServer(stdio("c", &["--y"]))).unwrap();
        let missing = apply_edit(&mut config, &ConfigEdit::UpdateServer(stdio("zz", &[])));
        let in_use = apply_edit(
            &mut config,
            &ConfigEdit::RemoveServer(ServerName::new("a").unwrap()),
        );
        apply_edit(
            &mut config,
            &ConfigEdit::RemoveServer(ServerName::new("b").unwrap()),
        )
        .unwrap();

        assert!(
            matches!(duplicate, Err(Error::EditConflict(_))),
            "{duplicate:?}"
        );
        assert!(
            matches!(missing, Err(Error::UnknownServer(_))),
            "{missing:?}"
        );
        let in_use = in_use.unwrap_err().to_string();
        assert!(in_use.contains("profile(s) p"), "{in_use}");
        let names: Vec<&str> = config.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a", "c"]);
        assert!(
            matches!(&config.servers[1].transport, Transport::Stdio { args, .. } if args == &["--y"])
        );
    }

    #[test]
    fn profile_edits_should_check_names_and_servers() {
        let mut config = base();
        let ghost = apply_edit(
            &mut config,
            &ConfigEdit::SetProfile(profile("q", &["ghost"])),
        );
        let builtin = apply_edit(&mut config, &ConfigEdit::SetProfile(profile("all", &["a"])));
        let bad_name = apply_edit(
            &mut config,
            &ConfigEdit::SetProfile(profile("Web Tools", &["a"])),
        );
        let twice = apply_edit(
            &mut config,
            &ConfigEdit::SetProfile(profile("q", &["a", "a"])),
        );
        let before = config.clone();
        apply_edit(
            &mut config,
            &ConfigEdit::SetProfile(profile("p", &["a", "b"])),
        )
        .unwrap();
        apply_edit(&mut config, &ConfigEdit::SetProfile(profile("q", &["b"]))).unwrap();
        let gone = apply_edit(&mut config, &ConfigEdit::RemoveProfile("nope".into()));
        apply_edit(&mut config, &ConfigEdit::RemoveProfile("q".into())).unwrap();

        assert!(ghost.unwrap_err().to_string().contains("ghost"));
        assert!(matches!(builtin, Err(Error::Edit(_))));
        assert!(matches!(bad_name, Err(Error::Edit(_))));
        assert!(matches!(twice, Err(Error::Edit(_))));
        assert_eq!(before, base(), "a refused edit changed nothing");
        assert!(gone.is_err());
        assert_eq!(config.profiles, vec![profile("p", &["a", "b"])]);
    }

    #[test]
    fn definitions_carrying_credentials_should_be_refused_without_their_values() {
        let token_arg = stdio("gh", &["--token", "placeholder"]);
        let mut env_secret = stdio("gh", &[]);
        if let Transport::Stdio { env, .. } = &mut env_secret.transport {
            env.insert("GITHUB_TOKEN".into(), "placeholder-value".into());
        }
        let mut relative = stdio("gh", &[]);
        if let Transport::Stdio { cwd, .. } = &mut relative.transport {
            *cwd = Some("relative/dir".into());
        }
        let header = ServerSpec::new(
            ServerName::new("web").unwrap(),
            Transport::Http {
                url: "https://example.test/mcp".into(),
                headers: BTreeMap::from([("Authorization".into(), "Bearer placeholder".into())]),
                secret_headers: Vec::new(),
            },
        );
        let query = ServerSpec::new(
            ServerName::new("web").unwrap(),
            Transport::Http {
                url: "https://example.test/mcp?api_key=placeholder".into(),
                headers: BTreeMap::new(),
                secret_headers: vec!["Authorization".into()],
            },
        );
        let fine = ServerSpec::new(
            ServerName::new("web").unwrap(),
            Transport::Http {
                url: "https://example.test/mcp".into(),
                headers: BTreeMap::new(),
                secret_headers: vec!["Authorization".into()],
            },
        );

        for spec in [token_arg, env_secret, relative, header, query] {
            let err = check_server_spec(&spec).unwrap_err().to_string();
            assert!(
                !err.contains("placeholder")
                    && matches!(check_server_spec(&spec), Err(Error::Edit(_))),
                "{err}"
            );
        }
        check_server_spec(&fine).unwrap();
        check_server_spec(&stdio("plain", &["--port", "3000"])).unwrap();
    }

    #[test]
    fn a_write_should_keep_a_backup_and_refuse_a_file_changed_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.toml");
        let (_, empty) = read_config_file(&path).unwrap();
        let first = write_config_file(&path, &base(), &empty).unwrap();
        let mut second = base();
        apply_edit(&mut second, &ConfigEdit::AddServer(stdio("c", &[]))).unwrap();
        let stale = write_config_file(&path, &second, &empty);
        let written = write_config_file(&path, &second, &first).unwrap();
        let (read_back, read_fingerprint) = read_config_file(&path).unwrap();
        let backup = read_config_file(&backup_path(&path)).unwrap().0;
        // A hand edit after the last read.
        let hand = std::fs::read_to_string(&path).unwrap() + "\n# edited by hand\n";
        std::fs::write(&path, &hand).unwrap();
        let after_hand = write_config_file(&path, &base(), &written);

        assert!(matches!(stale, Err(Error::FileChanged(_))), "{stale:?}");
        assert_eq!((read_back, read_fingerprint), (second, written));
        assert_eq!(backup, base());
        assert!(matches!(after_hand, Err(Error::FileChanged(_))));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            hand,
            "the hand edit was lost"
        );
    }

    #[test]
    fn a_failing_write_should_leave_the_old_file_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.toml");
        let first = write_config_file(&path, &base(), &ConfigFingerprint::absent()).unwrap();
        let before = std::fs::read(&path).unwrap();
        // The temporary file cannot be created: a folder holds its name.
        std::fs::create_dir(dir.path().join("mcp.toml.tmp")).unwrap();
        let mut next = base();
        apply_edit(&mut next, &ConfigEdit::AddServer(stdio("c", &[]))).unwrap();

        let failed = write_config_file(&path, &next, &first);

        assert!(matches!(failed, Err(Error::File { .. })), "{failed:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(fingerprint_file(&path).unwrap(), first);
    }
}
