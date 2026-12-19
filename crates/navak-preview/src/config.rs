//! Reading and checking the launch configuration of a project.
//!
//! Two files are read, the first that exists wins:
//!
//! 1. `.navak/launch.toml`: `[[server]]` tables with `name`, `command`, `args`, `cwd`,
//!    `env`, `port`, `auto_port`, `url` and `ready` (a pattern for the "ready" log line).
//! 2. `.claude/launch.json`, as Claude Code Desktop writes it: JSON with comments,
//!    `{"version": "0.0.1", "configurations": [...]}` with `name`, `runtimeExecutable`,
//!    `runtimeArgs`, `port` (3000 by default), `cwd` (`${workspaceFolder}` allowed), `env`,
//!    `autoPort`, `program` and `args` (a script run with `node`) and `url`. Unknown fields
//!    such as `autoVerify` are ignored. Navak also accepts `ready` there.
//!
//! An entry that fails a check does not hide the others: it lands in
//! [`LaunchFile::invalid`] with the reason, so the panel can show it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::jsonc;

/// Where Claude Code Desktop keeps the preview configuration, relative to the project root.
pub const LAUNCH_JSON: &str = ".claude/launch.json";
/// Navak's own configuration file, relative to the project root. Read before [`LAUNCH_JSON`].
pub const LAUNCH_TOML: &str = ".navak/launch.toml";
/// The port an entry gets when it names none, as in Claude Code Desktop.
pub const DEFAULT_PORT: u16 = 3000;
/// Largest configuration file read; a launch file is a few hundred bytes.
const MAX_FILE_BYTES: u64 = 256 * 1024;

/// What happens when the preferred port is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoPort {
    /// `autoPort` not set: move to a free port, unless the port is pinned inside a package
    /// script that the arguments cannot override.
    Unset,
    /// `autoPort: true`: always move to a free port.
    Free,
    /// `autoPort: false`: fail; the server needs exactly this port (OAuth callbacks, CORS).
    Fixed,
}

/// Which file the configuration came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `.navak/launch.toml`.
    NavakToml,
    /// `.claude/launch.json`.
    ClaudeJson,
}

/// The program a server entry runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerCommand {
    /// Program name or path as written (`npm`, `node`, `./bin/serve.exe`).
    pub program: String,
    /// Arguments, as written (before any port rewrite).
    pub args: Vec<String>,
}

impl ServerCommand {
    /// Argument indices and credential suffixes, including the value after a named flag.
    /// Keeps argument boundaries for the card and shares the same values with the log mask.
    pub fn credential_arguments(&self) -> impl Iterator<Item = (usize, &str)> {
        let mut next_is_secret = false;
        self.args
            .iter()
            .enumerate()
            .filter_map(move |(index, arg)| {
                if std::mem::take(&mut next_is_secret) {
                    return Some((index, arg.as_str()));
                }
                if let Some((key, value)) = arg.split_once('=') {
                    return navak_redact::is_secret_key(key).then_some((index, value));
                }
                next_is_secret = arg.starts_with('-') && navak_redact::is_secret_key(arg);
                None
            })
    }

    /// The command as one line for people: arguments with spaces are quoted.
    pub fn display(&self) -> String {
        let mut line = quote(&self.program);
        for arg in &self.args {
            line.push(' ');
            line.push_str(&quote(arg));
        }
        line
    }
}

fn quote(word: &str) -> String {
    if word.is_empty() || word.contains([' ', '\t', '"']) {
        format!("\"{}\"", word.replace('"', "\\\""))
    } else {
        word.to_owned()
    }
}

/// `http` or `https`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// Plain HTTP.
    Http,
    /// HTTPS (local certificates).
    Https,
}

/// An address on this machine: `localhost`, a `*.localhost` name, `127.0.0.1` or `[::1]`,
/// with nothing after the origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalUrl {
    /// The scheme.
    pub scheme: Scheme,
    /// The host as written, lower case (`localhost`, `app.localhost`, `127.0.0.1`, `[::1]`).
    pub host: String,
    /// The port, explicit or the scheme's default.
    pub port: u16,
}

impl LocalUrl {
    /// Parses and checks `text`. The rules follow Claude Code Desktop: `http` or `https`, no
    /// user name or password, a local host, and the origin alone (no path, query or fragment;
    /// a single trailing `/` is fine).
    ///
    /// # Errors
    ///
    /// [`InvalidReason`] naming what is wrong.
    pub fn parse(text: &str) -> Result<Self, InvalidReason> {
        let bad = |why: &'static str| InvalidReason::Url {
            url: text.to_owned(),
            why,
        };
        let (scheme, rest) = if let Some(rest) = strip_prefix_ci(text, "http://") {
            (Scheme::Http, rest)
        } else if let Some(rest) = strip_prefix_ci(text, "https://") {
            (Scheme::Https, rest)
        } else {
            return Err(bad("only http and https addresses are allowed"));
        };
        let (authority, tail) = match rest.find(['/', '?', '#']) {
            Some(at) => rest.split_at(at),
            None => (rest, ""),
        };
        if !(tail.is_empty() || tail == "/") {
            return Err(bad(
                "a local address must be the origin alone, without a path, query or fragment",
            ));
        }
        if authority.contains('@') {
            return Err(bad("an address must not contain a user name or password"));
        }
        let (host, port) =
            split_host_port(authority).ok_or_else(|| bad("the port is not valid"))?;
        let host = host.to_ascii_lowercase();
        if !is_local_host(&host) {
            return Err(bad(
                "the preview only opens addresses on this machine (localhost, *.localhost, 127.0.0.1, [::1])",
            ));
        }
        let port = match port {
            Some(port) => port,
            None => match scheme {
                Scheme::Http => 80,
                Scheme::Https => 443,
            },
        };
        Ok(Self { scheme, host, port })
    }

    /// The same address on another port.
    pub fn with_port(&self, port: u16) -> Self {
        Self {
            port,
            ..self.clone()
        }
    }

    /// `scheme://host:port/`.
    pub fn to_url(&self) -> String {
        let scheme = match self.scheme {
            Scheme::Http => "http",
            Scheme::Https => "https",
        };
        format!("{scheme}://{}:{}/", self.host, self.port)
    }

    /// The loopback addresses to try for this host, in order. A name such as `localhost`
    /// may be served on IPv4 or IPv6 only (Node resolves it to `::1` on some machines), so
    /// both are tried; a literal address is tried alone.
    pub fn connect_ips(&self) -> Vec<std::net::IpAddr> {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        match self.host.as_str() {
            "[::1]" => vec![IpAddr::V6(Ipv6Addr::LOCALHOST)],
            "127.0.0.1" => vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            _ => vec![
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(Ipv6Addr::LOCALHOST),
            ],
        }
    }

    /// The default address for a port: `http://localhost:<port>/`.
    pub fn localhost(port: u16) -> Self {
        Self {
            scheme: Scheme::Http,
            host: "localhost".to_owned(),
            port,
        }
    }
}

impl fmt::Display for LocalUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_url())
    }
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// `host[:port]` or `[v6][:port]`. `None` when the port is not a number in 1..=65535.
fn split_host_port(authority: &str) -> Option<(&str, Option<u16>)> {
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']')?;
        let (host, rest) = authority.split_at(end + 1);
        match rest.strip_prefix(':') {
            Some(port) => (host, Some(port)),
            None if rest.is_empty() => (host, None),
            None => return None,
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port = match port {
        Some(text) => {
            let port: u16 = text.parse().ok()?;
            if port == 0 {
                return None;
            }
            Some(port)
        }
        None => None,
    };
    Some((host, port))
}

fn is_local_host(host: &str) -> bool {
    if host == "localhost" || host == "127.0.0.1" || host == "[::1]" {
        return true;
    }
    // `app.localhost`: every label a plain DNS label, so `evil.com#.localhost` cannot pass.
    host.strip_suffix(".localhost").is_some_and(|name| {
        !name.is_empty()
            && name.split('.').all(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    })
}

/// One checked server entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// The entry's name, unique in the file.
    pub name: String,
    /// What to run; `None` attaches to a server the owner runs himself at [`Self::url`].
    pub command: Option<ServerCommand>,
    /// Working directory: absolute, inside the project root.
    pub cwd: PathBuf,
    /// Extra environment variables.
    pub env: BTreeMap<String, String>,
    /// The preferred port.
    pub port: u16,
    /// What to do when [`Self::port`] is taken.
    pub auto_port: AutoPort,
    /// The address the preview opens; `http://localhost:<port>/` when not set.
    pub url: Option<LocalUrl>,
    /// A pattern (regular expression) for the line that says the server is ready.
    pub ready: Option<String>,
}

impl ServerConfig {
    /// The address the preview opens on `port`.
    pub fn url_on(&self, port: u16) -> LocalUrl {
        match &self.url {
            Some(url) => url.with_port(port),
            None => LocalUrl::localhost(port),
        }
    }
}

/// A non-fatal remark about an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigWarning {
    /// An `env` key that names a secret; the file is usually committed.
    SecretInEnv {
        /// The entry.
        server: String,
        /// The variable name.
        key: String,
    },
}

/// An entry that failed a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidConfig {
    /// The entry's name, or `#<index>` when it has none.
    pub server: String,
    /// What is wrong.
    pub reason: InvalidReason,
}

/// Why an entry was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InvalidReason {
    /// No `name`.
    #[error("the entry has no name")]
    NoName,
    /// Two entries share a name.
    #[error("another entry already uses this name")]
    DuplicateName,
    /// Neither a command nor a `url` to attach to.
    #[error("the entry names neither a command (runtimeExecutable or program) nor a url")]
    NothingToRun,
    /// The program is empty or holds a control character.
    #[error("the command is empty or contains a control character")]
    BadProgram,
    /// An argument holds a NUL or a line break.
    #[error("argument {index} contains a control character")]
    BadArgument {
        /// Position of the argument.
        index: usize,
    },
    /// The port is outside 1..=65535.
    #[error("port {port} is outside 1..65535")]
    BadPort {
        /// The value as written.
        port: i64,
    },
    /// The working directory leaves the project.
    #[error("the working directory {cwd} is outside the project")]
    CwdOutsideProject {
        /// The value as written.
        cwd: String,
    },
    /// An environment variable name or value that Windows cannot take.
    #[error("environment variable {key:?} has an invalid name or value")]
    BadEnv {
        /// The name as written.
        key: String,
    },
    /// The `url` breaks a rule.
    #[error("url {url}: {why}")]
    Url {
        /// The value as written.
        url: String,
        /// Which rule.
        why: &'static str,
    },
    /// The `url` names a port other than the entry's port.
    #[error("url {url} uses port {url_port}, but the entry's port is {port}")]
    UrlPortMismatch {
        /// The value as written.
        url: String,
        /// The url's port.
        url_port: u16,
        /// The entry's port.
        port: u16,
    },
    /// `ready` is not a valid pattern.
    #[error("the ready pattern is not a valid regular expression: {message}")]
    BadReadyPattern {
        /// The parser's message.
        message: String,
    },
}

/// The configuration file of a project after checking.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchFile {
    /// Which file this is.
    pub source: Source,
    /// Its full path.
    pub path: PathBuf,
    /// Entries that passed every check, in file order.
    pub servers: Vec<ServerConfig>,
    /// Entries that did not, with the reason.
    pub invalid: Vec<InvalidConfig>,
    /// Remarks that do not stop an entry.
    pub warnings: Vec<ConfigWarning>,
    // Includes invalid entries. Their environment still belongs to the project.
    secret_values: BTreeSet<String>,
}

impl fmt::Debug for LaunchFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchFile")
            .field("source", &self.source)
            .field("valid_count", &self.servers.len())
            .field("invalid_count", &self.invalid.len())
            .finish_non_exhaustive()
    }
}

impl LaunchFile {
    /// Adds all entries' environment credentials to the mask for one read or server run.
    pub fn project_mask(
        &self,
        base: std::sync::Arc<dyn crate::PreviewMask>,
    ) -> std::sync::Arc<dyn crate::PreviewMask> {
        crate::logbuf::scoped_mask(base, self.secret_values.clone())
    }

    /// The entry called `name`, or the first entry when `name` is `None`.
    pub fn server(&self, name: Option<&str>) -> Option<&ServerConfig> {
        match name {
            Some(name) => self.servers.iter().find(|server| server.name == name),
            None => self.servers.first(),
        }
    }
}

/// A configuration file that cannot be used at all.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The file exists but cannot be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The file is larger than a launch file can sensibly be.
    #[error("{path} is larger than {MAX_FILE_BYTES} bytes")]
    TooLarge {
        /// The file.
        path: PathBuf,
    },
    /// The file is not valid JSON or TOML, or has the wrong shape.
    #[error("{path}: {message}")]
    Syntax {
        /// The file.
        path: PathBuf,
        /// The parser's message, with line and column.
        message: String,
    },
}

/// Reads the configuration of the project at `root`: `.navak/launch.toml` if it exists,
/// otherwise `.claude/launch.json`. `Ok(None)` when neither exists.
///
/// # Errors
///
/// [`ConfigError`] when the file cannot be read or parsed. Problems with single entries are
/// not errors; they are listed in [`LaunchFile::invalid`].
pub fn load(root: &Path) -> Result<Option<LaunchFile>, ConfigError> {
    let toml_path = root.join(LAUNCH_TOML);
    if let Some(text) = read_small(root, LAUNCH_TOML)? {
        return parse_toml(&text, root, toml_path).map(Some);
    }
    let json_path = root.join(LAUNCH_JSON);
    if let Some(text) = read_small(root, LAUNCH_JSON)? {
        return parse_json(&text, root, json_path).map(Some);
    }
    Ok(None)
}

fn read_small(root: &Path, relative: &str) -> Result<Option<String>, ConfigError> {
    use std::io::Read as _;
    let path = root.join(relative);
    let io = |source| ConfigError::Io {
        path: path.clone(),
        source,
    };
    #[cfg(windows)]
    let file = {
        use navak_files::{Error, RelPath, Root};
        let absolute = std::path::absolute(root).map_err(io)?;
        match Root::new(&absolute).and_then(|root| root.open_local_file(&RelPath::parse(relative)?))
        {
            Ok(file) => file,
            Err(Error::NotFound) => return Ok(None),
            Err(error) => return Err(io(std::io::Error::other(error))),
        }
    };
    #[cfg(not(windows))]
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let too_large = || ConfigError::TooLarge { path: path.clone() };
    if file.metadata().map_err(io)?.len() > MAX_FILE_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(too_large());
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| io(std::io::Error::new(std::io::ErrorKind::InvalidData, error)))
}

#[derive(Deserialize)]
struct JsonFile {
    #[serde(default)]
    configurations: Vec<JsonEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonEntry {
    name: Option<String>,
    runtime_executable: Option<String>,
    #[serde(default)]
    runtime_args: Vec<String>,
    port: Option<i64>,
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    auto_port: Option<bool>,
    program: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    url: Option<String>,
    ready: Option<String>,
}

#[derive(Deserialize)]
struct TomlFile {
    #[serde(default)]
    server: Vec<TomlEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlEntry {
    name: Option<String>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    port: Option<i64>,
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    auto_port: Option<bool>,
    url: Option<String>,
    ready: Option<String>,
}

/// An entry from either file before checking.
struct RawEntry {
    name: Option<String>,
    command: Option<ServerCommand>,
    port: Option<i64>,
    cwd: Option<String>,
    env: BTreeMap<String, String>,
    auto_port: Option<bool>,
    url: Option<String>,
    ready: Option<String>,
}

impl From<JsonEntry> for RawEntry {
    fn from(entry: JsonEntry) -> Self {
        // As in VS Code: `program` is a script for `runtimeExecutable` (Node by default);
        // without `program`, `runtimeExecutable` runs with `runtimeArgs` alone.
        let command = match (entry.program, entry.runtime_executable) {
            (Some(program), runtime) => {
                let mut args = entry.runtime_args;
                args.push(program);
                args.extend(entry.args);
                Some(ServerCommand {
                    program: runtime.unwrap_or_else(|| "node".to_owned()),
                    args,
                })
            }
            (None, Some(runtime)) => Some(ServerCommand {
                program: runtime,
                args: entry.runtime_args,
            }),
            (None, None) => None,
        };
        Self {
            name: entry.name,
            command,
            port: entry.port,
            cwd: entry.cwd,
            env: entry.env,
            auto_port: entry.auto_port,
            url: entry.url,
            ready: entry.ready,
        }
    }
}

impl From<TomlEntry> for RawEntry {
    fn from(entry: TomlEntry) -> Self {
        Self {
            name: entry.name,
            command: entry.command.map(|program| ServerCommand {
                program,
                args: entry.args,
            }),
            port: entry.port,
            cwd: entry.cwd,
            env: entry.env,
            auto_port: entry.auto_port,
            url: entry.url,
            ready: entry.ready,
        }
    }
}

/// Parses `.claude/launch.json` text for the project at `root`.
///
/// # Errors
///
/// [`ConfigError::Syntax`] when the text is not JSON with comments of the expected shape.
pub fn parse_json(text: &str, root: &Path, path: PathBuf) -> Result<LaunchFile, ConfigError> {
    let file: JsonFile =
        serde_json::from_str(&jsonc::strip(text)).map_err(|err| ConfigError::Syntax {
            path: path.clone(),
            message: err.to_string(),
        })?;
    let raw = file
        .configurations
        .into_iter()
        .map(RawEntry::from)
        .collect();
    Ok(check_all(raw, root, Source::ClaudeJson, path))
}

/// Parses `.navak/launch.toml` text for the project at `root`.
///
/// # Errors
///
/// [`ConfigError::Syntax`] when the text is not TOML of the expected shape.
pub fn parse_toml(text: &str, root: &Path, path: PathBuf) -> Result<LaunchFile, ConfigError> {
    let file: TomlFile = toml::from_str(text).map_err(|err| ConfigError::Syntax {
        path: path.clone(),
        message: err.to_string(),
    })?;
    let raw = file.server.into_iter().map(RawEntry::from).collect();
    Ok(check_all(raw, root, Source::NavakToml, path))
}

fn check_all(raw: Vec<RawEntry>, root: &Path, source: Source, path: PathBuf) -> LaunchFile {
    let mut file = LaunchFile {
        source,
        path,
        servers: Vec::new(),
        invalid: Vec::new(),
        warnings: Vec::new(),
        secret_values: BTreeSet::new(),
    };
    let mut names = HashSet::new();
    for (index, entry) in raw.into_iter().enumerate() {
        if let Some(command) = &entry.command {
            file.secret_values.extend(
                command
                    .credential_arguments()
                    .map(|(_, value)| value)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned),
            );
        }
        file.secret_values.extend(
            entry
                .env
                .iter()
                .filter(|(key, value)| navak_redact::is_secret_key(key) && !value.is_empty())
                .map(|(_, value)| value.clone()),
        );
        let label = entry
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| format!("#{index}"));
        let checked = check(entry, root).and_then(|server| {
            if names.insert(server.name.clone()) {
                Ok(server)
            } else {
                Err(InvalidReason::DuplicateName)
            }
        });
        match checked {
            Ok(server) => {
                for key in server.env.keys() {
                    if navak_redact::is_secret_key(key) {
                        file.warnings.push(ConfigWarning::SecretInEnv {
                            server: server.name.clone(),
                            key: key.clone(),
                        });
                    }
                }
                file.servers.push(server);
            }
            Err(reason) => file.invalid.push(InvalidConfig {
                server: label,
                reason,
            }),
        }
    }
    file
}

fn has_control(text: &str) -> bool {
    text.chars().any(|c| c == '\0' || c == '\n' || c == '\r')
}

fn check(entry: RawEntry, root: &Path) -> Result<ServerConfig, InvalidReason> {
    let name = entry
        .name
        .filter(|name| !name.trim().is_empty())
        .ok_or(InvalidReason::NoName)?;
    if let Some(command) = &entry.command {
        if command.program.trim().is_empty() || has_control(&command.program) {
            return Err(InvalidReason::BadProgram);
        }
        if let Some(index) = command.args.iter().position(|arg| has_control(arg)) {
            return Err(InvalidReason::BadArgument { index });
        }
    }
    let url = entry.url.as_deref().map(LocalUrl::parse).transpose()?;
    if entry.command.is_none() && url.is_none() {
        return Err(InvalidReason::NothingToRun);
    }
    let port = match entry.port {
        Some(port) => u16::try_from(port)
            .ok()
            .filter(|port| *port != 0)
            .ok_or(InvalidReason::BadPort { port })?,
        // A url without a command attaches to that server, so its port is the url's.
        None => match (&entry.command, &url) {
            (None, Some(url)) => url.port,
            _ => DEFAULT_PORT,
        },
    };
    if let (Some(url), Some(text)) = (&url, &entry.url)
        && url.port != port
    {
        return Err(InvalidReason::UrlPortMismatch {
            url: text.clone(),
            url_port: url.port,
            port,
        });
    }
    for (key, value) in &entry.env {
        if key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0') {
            return Err(InvalidReason::BadEnv { key: key.clone() });
        }
    }
    if let Some(pattern) = &entry.ready {
        regex::Regex::new(pattern).map_err(|err| InvalidReason::BadReadyPattern {
            message: err.to_string(),
        })?;
    }
    let cwd = resolve_cwd(entry.cwd.as_deref(), root)?;
    let auto_port = match entry.auto_port {
        None => AutoPort::Unset,
        Some(true) => AutoPort::Free,
        Some(false) => AutoPort::Fixed,
    };
    Ok(ServerConfig {
        name,
        command: entry.command,
        cwd,
        env: entry.env,
        port,
        auto_port,
        url,
        ready: entry.ready,
    })
}

/// The working directory, absolute and inside `root`. Relative paths are relative to the
/// root; `${workspaceFolder}` stands for the root; `..` is refused outright, because a
/// lexical check cannot tell where it ends up once links are involved.
fn resolve_cwd(cwd: Option<&str>, root: &Path) -> Result<PathBuf, InvalidReason> {
    let Some(text) = cwd else {
        return Ok(root.to_path_buf());
    };
    let outside = || InvalidReason::CwdOutsideProject {
        cwd: text.to_owned(),
    };
    let replaced = text.replace("${workspaceFolder}", &root.to_string_lossy());
    let path = Path::new(&replaced);
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(outside());
    }
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
        // `\dir` or `C:dir`: rooted or drive-relative, never inside the project for sure.
        return Err(outside());
    } else {
        root.join(path)
    };
    if joined.starts_with(root) {
        return Ok(joined);
    }
    // Preserve another spelling of the same existing project on ordinary NTFS.
    // Case-sensitive siblings have distinct canonical names. The subfolder may not exist yet.
    let depth = root.components().count();
    let mut parts = joined.components();
    let prefix: PathBuf = parts.by_ref().take(depth).collect();
    if std::fs::canonicalize(&prefix).map_err(|_| outside())?
        != std::fs::canonicalize(root).map_err(|_| outside())?
    {
        return Err(outside());
    }
    Ok(root.join(parts.as_path()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from(r"C:\work\shop")
    }

    #[test]
    fn absolute_cwd_accepts_an_alias_only_when_it_resolves_to_the_same_project() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("Preview");
        let other = temp.path().join("preview");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let cwd = other.join("app");
        let result = resolve_cwd(cwd.to_str(), &project);
        if std::fs::canonicalize(&project).unwrap() == std::fs::canonicalize(other).unwrap() {
            assert_eq!(result.unwrap(), project.join("app"));
        } else {
            assert!(matches!(
                result,
                Err(InvalidReason::CwdOutsideProject { .. })
            ));
        }
    }

    fn json(text: &str) -> LaunchFile {
        parse_json(text, &root(), root().join(LAUNCH_JSON)).unwrap()
    }

    #[test]
    fn the_documented_example_reads_with_defaults() {
        let file = json(
            r#"{
              // written by Claude Code Desktop
              "version": "0.0.1",
              "autoVerify": false,
              "configurations": [
                { "name": "my-app", "runtimeExecutable": "npm", "runtimeArgs": ["run", "dev"] },
              ]
            }"#,
        );
        assert!(file.invalid.is_empty(), "{:?}", file.invalid);
        let server = file.server(None).unwrap();
        assert_eq!(server.name, "my-app");
        assert_eq!(
            server.command,
            Some(ServerCommand {
                program: "npm".into(),
                args: vec!["run".into(), "dev".into()]
            })
        );
        assert_eq!(server.port, DEFAULT_PORT);
        assert_eq!(server.auto_port, AutoPort::Unset);
        assert_eq!(server.cwd, root());
        assert_eq!(server.url_on(3000).to_url(), "http://localhost:3000/");
    }

    #[test]
    fn program_runs_with_node_and_its_args() {
        let file = json(
            r#"{"configurations": [{"name": "s", "program": "server.js", "args": ["--verbose"], "port": 4000, "autoPort": false}]}"#,
        );
        let server = file.server(Some("s")).unwrap();
        let command = server.command.as_ref().unwrap();
        assert_eq!(command.program, "node");
        assert_eq!(command.args, ["server.js", "--verbose"]);
        assert_eq!(server.port, 4000);
        assert_eq!(server.auto_port, AutoPort::Fixed);
    }

    #[test]
    fn multiple_servers_with_cwd_and_env() {
        let file = json(
            r#"{"configurations": [
                {"name": "frontend", "runtimeExecutable": "npm", "runtimeArgs": ["run","dev"], "cwd": "apps/web", "port": 3000, "autoPort": true},
                {"name": "api", "runtimeExecutable": "npm", "runtimeArgs": ["run","start"], "cwd": "${workspaceFolder}/server", "port": 8080, "env": {"NODE_ENV": "development"}}
            ]}"#,
        );
        assert_eq!(file.servers.len(), 2);
        assert_eq!(file.servers[0].cwd, root().join("apps/web"));
        assert_eq!(file.servers[0].auto_port, AutoPort::Free);
        assert!(file.servers[1].cwd.ends_with("server"));
        assert_eq!(file.servers[1].env["NODE_ENV"], "development");
    }

    #[test]
    fn url_without_command_attaches_on_the_url_port() {
        let file =
            json(r#"{"configurations": [{"name": "mine", "url": "https://app.localhost:3443"}]}"#);
        let server = file.server(None).unwrap();
        assert!(server.command.is_none());
        assert_eq!(server.port, 3443);
        assert_eq!(server.url.as_ref().unwrap().scheme, Scheme::Https);
    }

    #[test]
    fn bad_entries_are_listed_and_do_not_hide_good_ones() {
        let file = json(
            r#"{"configurations": [
                {"name": "ok", "runtimeExecutable": "npm"},
                {"name": "far", "runtimeExecutable": "npm", "url": "http://example.com:3000"},
                {"name": "path", "runtimeExecutable": "npm", "url": "http://localhost:3000/admin"},
                {"name": "user", "runtimeExecutable": "npm", "url": "http://me:pw@localhost:3000"},
                {"name": "mismatch", "runtimeExecutable": "npm", "port": 3001, "url": "http://localhost:3000"},
                {"name": "ftp", "runtimeExecutable": "npm", "url": "ftp://localhost:3000"},
                {"name": "trick", "runtimeExecutable": "npm", "url": "http://evil.com#.localhost:3000"},
                {"name": "port0", "runtimeExecutable": "npm", "port": 0},
                {"name": "bigport", "runtimeExecutable": "npm", "port": 70000},
                {"name": "up", "runtimeExecutable": "npm", "cwd": "../other"},
                {"name": "abs", "runtimeExecutable": "npm", "cwd": "D:\\elsewhere"},
                {"name": "nothing"},
                {"runtimeExecutable": "npm"},
                {"name": "ok", "runtimeExecutable": "yarn"},
                {"name": "nl", "runtimeExecutable": "npm", "runtimeArgs": ["a\nb"]},
                {"name": "env", "runtimeExecutable": "npm", "env": {"A=B": "x"}},
                {"name": "re", "runtimeExecutable": "npm", "ready": "(unclosed"}
            ]}"#,
        );
        assert_eq!(file.servers.len(), 1);
        assert_eq!(file.servers[0].command.as_ref().unwrap().program, "npm");
        let names: Vec<_> = file.invalid.iter().map(|bad| bad.server.as_str()).collect();
        assert_eq!(
            names,
            [
                "far", "path", "user", "mismatch", "ftp", "trick", "port0", "bigport", "up", "abs",
                "nothing", "#12", "ok", "nl", "env", "re"
            ]
        );
        assert!(matches!(
            file.invalid[3].reason,
            InvalidReason::UrlPortMismatch {
                url_port: 3000,
                port: 3001,
                ..
            }
        ));
        assert_eq!(file.invalid[12].reason, InvalidReason::DuplicateName);
    }

    #[test]
    fn local_urls_that_pass() {
        for (text, port) in [
            ("http://localhost:3000", 3000),
            ("http://localhost:3000/", 3000),
            ("HTTP://LOCALHOST", 80),
            ("https://127.0.0.1", 443),
            ("http://[::1]:5173", 5173),
            ("http://my-app.dev.localhost:8080", 8080),
        ] {
            assert_eq!(LocalUrl::parse(text).unwrap().port, port, "{text}");
        }
        for text in [
            "http://0.0.0.0:3000",
            "http://192.168.1.5:3000",
            "http://localhost.example.com:3000",
            "http://localhost:3000?x=1",
            "http://.localhost:3000",
            "http://localhost:abc",
            "javascript:alert(1)",
        ] {
            assert!(LocalUrl::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn secret_looking_env_keys_are_warned_about() {
        let file = json(
            r#"{"configurations": [{"name": "s", "runtimeExecutable": "npm", "env": {"API_KEY": "x", "NODE_ENV": "y"}}]}"#,
        );
        assert_eq!(
            file.warnings,
            [ConfigWarning::SecretInEnv {
                server: "s".into(),
                key: "API_KEY".into()
            }]
        );
    }

    #[test]
    fn navak_toml_reads() {
        let text = r#"
[[server]]
name = "web"
command = "pnpm"
args = ["dev"]
port = 5173
auto_port = true
ready = "ready in \\d+ ms"
url = "http://localhost:5173"
[server.env]
NODE_ENV = "development"
"#;
        let file = parse_toml(text, &root(), root().join(LAUNCH_TOML)).unwrap();
        assert!(file.invalid.is_empty(), "{:?}", file.invalid);
        let server = file.server(Some("web")).unwrap();
        assert_eq!(server.port, 5173);
        assert_eq!(server.ready.as_deref(), Some("ready in \\d+ ms"));
        assert_eq!(server.auto_port, AutoPort::Free);
    }

    #[test]
    fn a_broken_file_is_a_syntax_error() {
        let err = parse_json("{ nope", &root(), root().join(LAUNCH_JSON)).unwrap_err();
        assert!(matches!(err, ConfigError::Syntax { .. }));
    }

    #[test]
    fn toml_wins_over_json_and_missing_files_are_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).unwrap().is_none());
        std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
        std::fs::write(
            dir.path().join(LAUNCH_JSON),
            r#"{"configurations":[{"name":"j","runtimeExecutable":"npm"}]}"#,
        )
        .unwrap();
        assert_eq!(
            load(dir.path()).unwrap().unwrap().source,
            Source::ClaudeJson
        );
        std::fs::create_dir_all(dir.path().join(".navak")).unwrap();
        std::fs::write(
            dir.path().join(LAUNCH_TOML),
            "[[server]]\nname = \"t\"\ncommand = \"npm\"\n",
        )
        .unwrap();
        let file = load(dir.path()).unwrap().unwrap();
        assert_eq!(file.source, Source::NavakToml);
        assert_eq!(file.servers[0].name, "t");
    }

    #[test]
    fn display_quotes_arguments_with_spaces() {
        let command = ServerCommand {
            program: "node".into(),
            args: vec!["my server.js".into(), "-p".into(), "3000".into()],
        };
        assert_eq!(command.display(), "node \"my server.js\" -p 3000");
    }
}
