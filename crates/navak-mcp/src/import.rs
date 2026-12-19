//! Importing MCP servers from the configurations the owner already has: Claude Code's
//! `~/.claude.json` (top level and per project), a project's `.mcp.json`, and the config of
//! the TBXark `mcp-proxy` that served them before.
//!
//! Planning is a pure function over file contents, so it is tested with hand-written
//! fixtures; [`import_from_files`] is the thin layer that reads the files.
//!
//! Rules:
//!
//! - Every `env` value and every header value becomes a secret. The spec keeps only the
//!   names (`secret_env`, `secret_headers`); values go to a [`SecretSink`], never to
//!   `mcp.toml`.
//! - An argument or URL that looks like it carries a credential is imported unchanged with a
//!   warning: guessing which part is secret could break the server.
//! - An entry that only points at the old proxy (`http://127.0.0.1:8770/<name>/mcp`) is
//!   resolved to the real server from the proxy config, or skipped with a warning. The old
//!   proxy is never imported as an upstream.
//! - Names are normalized to the [`ServerName`] alphabet. When two sources define the same
//!   name, the first source wins and a warning names the others.
//! - `sse` servers are skipped with a warning: the gateway speaks streamable HTTP upstream.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use navak_core::mcp::{McpConfig, Policy, ServerName, ServerSpec, Transport};
use serde_json::{Map, Value};

use crate::secret::{Secret, SecretSink};
use crate::{Error, Result};

/// Port of the owner's previous proxy, used to recognise entries that point at it when no
/// proxy config is given.
pub const OLD_PROXY_PORT: u16 = 8770;

/// What kind of file an [`ImportSource`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// Claude Code's `~/.claude.json`: top-level and per-project `mcpServers`.
    ClaudeJson,
    /// A project's `.mcp.json`: top-level `mcpServers`.
    McpJson,
    /// The TBXark `mcp-proxy` `config.json`: top-level `mcpServers` plus `mcpProxy`.
    McpProxy,
}

/// One file's contents to import from.
#[derive(Clone)]
pub struct ImportSource {
    /// Where it came from, for warnings, e.g. the path.
    pub label: String,
    /// Its format.
    pub kind: SourceKind,
    /// Its text.
    pub text: String,
}

impl fmt::Debug for ImportSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The text holds secret values.
        f.debug_struct("ImportSource")
            .field("label", &self.label)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// A secret value found during import, to be stored under `server`/`name`.
#[derive(Debug)]
pub struct ImportedSecret {
    /// Server it belongs to.
    pub server: ServerName,
    /// Environment variable or header name.
    pub name: String,
    /// The value; prints as a redaction.
    pub value: Secret,
}

/// What an import would add.
#[derive(Debug, Default)]
pub struct ImportPlan {
    /// Servers found, in source order, first definition of each name only.
    pub servers: Vec<ServerSpec>,
    /// Secret values of those servers.
    pub secrets: Vec<ImportedSecret>,
    /// Everything skipped or suspicious, one line each. Never contains a secret value.
    pub warnings: Vec<String>,
}

/// What [`apply_import`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Servers added to the configuration.
    pub added: Vec<ServerName>,
    /// Servers left out because the configuration already has that name.
    pub skipped: Vec<ServerName>,
    /// Secrets written to the store.
    pub secrets_written: usize,
}

/// Files to import from.
#[derive(Debug, Clone, Default)]
pub struct ImportSources {
    /// `~/.claude.json`.
    pub claude_json: Option<PathBuf>,
    /// Project `.mcp.json` files.
    pub mcp_json: Vec<PathBuf>,
    /// The old proxy's `config.json`: used to resolve entries pointing at the proxy, and
    /// imported itself after the other sources.
    pub mcp_proxy: Option<PathBuf>,
}

impl ImportSources {
    /// `~/.claude.json` of the current user, if the home directory is known.
    pub fn user_defaults() -> Self {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
        Self {
            claude_json: home.map(|home| PathBuf::from(home).join(".claude.json")),
            ..Self::default()
        }
    }
}

/// Reads the files of `sources` and plans the import. Missing files are warnings.
///
/// # Errors
///
/// [`Error::File`] if a file exists but cannot be read, [`Error::Parse`] if one is not JSON.
pub fn import_from_files(sources: &ImportSources) -> Result<ImportPlan> {
    let mut texts = Vec::new();
    let mut missing = Vec::new();
    let mut read = |path: &Path, kind: SourceKind| -> Result<()> {
        match std::fs::read_to_string(path) {
            Ok(text) => texts.push(ImportSource {
                label: path.display().to_string(),
                kind,
                text,
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing.push(format!("{} does not exist", path.display()));
            }
            Err(source) => {
                return Err(Error::File {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
        Ok(())
    };
    if let Some(path) = &sources.claude_json {
        read(path, SourceKind::ClaudeJson)?;
    }
    for path in &sources.mcp_json {
        read(path, SourceKind::McpJson)?;
    }
    if let Some(path) = &sources.mcp_proxy {
        read(path, SourceKind::McpProxy)?;
    }
    let mut plan = plan_import(&texts)?;
    plan.warnings.splice(0..0, missing);
    Ok(plan)
}

/// One server definition as found in a source.
struct Found {
    origin: String,
    raw_name: String,
    entry: Map<String, Value>,
}

/// The servers of the old proxy, by name, and the port it listens on.
struct OldProxy {
    port: u16,
    servers: BTreeMap<String, Map<String, Value>>,
}

/// Plans an import from file contents. Sources come first-wins in the given order; an
/// [`SourceKind::McpProxy`] source also resolves entries of the other sources that point at
/// the proxy.
///
/// # Errors
///
/// [`Error::Parse`] if a source is not a JSON object.
pub fn plan_import(sources: &[ImportSource]) -> Result<ImportPlan> {
    let mut found = Vec::new();
    let mut proxy = None;
    for source in sources {
        let root: Value = serde_json::from_str(&source.text).map_err(|err| Error::Parse {
            path: PathBuf::from(&source.label),
            message: format!(
                "not valid JSON: line {}, column {}",
                err.line(),
                err.column()
            ),
        })?;
        let Some(root) = root.as_object() else {
            return Err(Error::Parse {
                path: PathBuf::from(&source.label),
                message: "the top level is not a JSON object".into(),
            });
        };
        collect(&mut found, &source.label, "", root.get("mcpServers"));
        match source.kind {
            SourceKind::ClaudeJson => {
                if let Some(projects) = root.get("projects").and_then(Value::as_object) {
                    for (project, settings) in projects {
                        collect(
                            &mut found,
                            &source.label,
                            &format!(" (project {project})"),
                            settings.get("mcpServers"),
                        );
                    }
                }
            }
            SourceKind::McpJson => {}
            SourceKind::McpProxy => {
                if proxy.is_none() {
                    proxy = Some(old_proxy(root));
                }
            }
        }
    }

    let mut plan = ImportPlan::default();
    let mut origins: BTreeMap<ServerName, String> = BTreeMap::new();
    for item in found {
        let Some(name) = normalize_name(&item.raw_name) else {
            plan.warnings.push(format!(
                "{}: skipped a server whose name has no usable characters",
                item.origin
            ));
            continue;
        };
        if let Some(first) = origins.get(&name) {
            plan.warnings.push(format!(
                "{}: server {name} is already defined in {first}; the first definition wins",
                item.origin
            ));
            continue;
        }
        let Some((entry, proxied_as)) =
            resolve_proxy_pointer(&item, proxy.as_ref(), &mut plan.warnings)
        else {
            continue;
        };
        if let Some(mut spec) = to_spec(&name, &item.origin, &entry, &mut plan) {
            if let Some(proxied_as) = proxied_as {
                // The proxy's name for the server says more than a short alias does.
                spec.policy = default_policy_with_hint(&spec, &proxied_as);
            }
            origins.insert(name, item.origin);
            plan.servers.push(spec);
        }
    }
    Ok(plan)
}

fn collect(found: &mut Vec<Found>, label: &str, scope: &str, servers: Option<&Value>) {
    let Some(servers) = servers.and_then(Value::as_object) else {
        return;
    };
    // Sorted by name on purpose: the iteration order of a JSON object depends on
    // whether `serde_json/preserve_order` is enabled somewhere in the build.
    let mut entries: Vec<_> = servers
        .iter()
        .filter_map(|(name, entry)| Some((name, entry.as_object()?)))
        .collect();
    entries.sort_by(|left, right| left.0.cmp(right.0));
    for (name, entry) in entries {
        found.push(Found {
            origin: format!("{label}{scope}"),
            raw_name: name.clone(),
            entry: entry.clone(),
        });
    }
}

fn old_proxy(root: &Map<String, Value>) -> OldProxy {
    let settings = root.get("mcpProxy").and_then(Value::as_object);
    let port = settings
        .and_then(|settings| settings.get("addr"))
        .and_then(Value::as_str)
        .and_then(|addr| addr.rsplit(':').next())
        .and_then(|port| port.parse().ok())
        .unwrap_or(OLD_PROXY_PORT);
    let servers = root
        .get("mcpServers")
        .and_then(Value::as_object)
        .map(|servers| {
            servers
                .iter()
                .filter_map(|(name, entry)| Some((name.clone(), entry.as_object()?.clone())))
                .collect()
        })
        .unwrap_or_default();
    OldProxy { port, servers }
}

/// The entry to import for `item`: itself, or the proxy's definition it points at together
/// with the proxy's name for it. `None` when it points at the proxy and cannot be resolved.
fn resolve_proxy_pointer(
    item: &Found,
    proxy: Option<&OldProxy>,
    warnings: &mut Vec<String>,
) -> Option<(Map<String, Value>, Option<String>)> {
    let Some(url) = item.entry.get("url").and_then(Value::as_str) else {
        return Some((item.entry.clone(), None));
    };
    let port = proxy.map_or(OLD_PROXY_PORT, |proxy| proxy.port);
    let Some(target) = proxy_target(url, port) else {
        return Some((item.entry.clone(), None));
    };
    match proxy.and_then(|proxy| proxy.servers.get(&target)) {
        Some(real) => Some((real.clone(), Some(target))),
        None => {
            warnings.push(format!(
                "{}: server {} points at the old MCP proxy (its server {target:?}) and no proxy \
                 config defines that server; skipped",
                item.origin, item.raw_name
            ));
            None
        }
    }
}

/// The server name in `http://127.0.0.1:<port>/<name>/(mcp|sse)`, if `url` points at the old
/// proxy.
pub(crate) fn proxy_target(url: &str, port: u16) -> Option<String> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = rest.split_once('/')?;
    let (host, url_port) = authority.rsplit_once(':')?;
    if !matches!(host, "127.0.0.1" | "localhost") || url_port.parse::<u16>().ok()? != port {
        return None;
    }
    let path = path.split(['?', '#']).next()?;
    let mut parts = path.trim_end_matches('/').split('/');
    let (name, tail) = (parts.next()?, parts.next()?);
    (parts.next().is_none() && matches!(tail, "mcp" | "sse") && !name.is_empty())
        .then(|| name.to_owned())
}

fn to_spec(
    name: &ServerName,
    origin: &str,
    entry: &Map<String, Value>,
    plan: &mut ImportPlan,
) -> Option<ServerSpec> {
    let kind = entry
        .get("type")
        .or_else(|| entry.get("transportType"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let strings = |key: &str| -> Vec<String> {
        entry
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let pairs = |key: &str| -> Vec<(String, String)> {
        entry
            .get(key)
            .and_then(Value::as_object)
            .map(|items| {
                items
                    .iter()
                    .map(|(k, v)| {
                        let value = match v {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        };
                        (k.clone(), value)
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let disabled = entry
        .get("options")
        .and_then(|options| options.get("disabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || entry
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);

    let transport = if kind == "sse" {
        plan.warnings.push(format!(
            "{origin}: server {name} uses the SSE transport, which the gateway does not speak \
             upstream; skipped"
        ));
        return None;
    } else if let Some(command) = entry.get("command").and_then(Value::as_str) {
        let args = strings("args");
        for warning in credential_warnings(name, &args) {
            plan.warnings.push(format!("{origin}: {warning}"));
        }
        let mut secret_env = Vec::new();
        for (key, value) in pairs("env") {
            plan.secrets.push(ImportedSecret {
                server: name.clone(),
                name: key.clone(),
                value: Secret::from(value),
            });
            secret_env.push(key);
        }
        Transport::Stdio {
            command: command.to_owned(),
            args,
            cwd: entry.get("cwd").and_then(Value::as_str).map(PathBuf::from),
            env: BTreeMap::new(),
            secret_env,
        }
    } else if let Some(url) = entry.get("url").and_then(Value::as_str) {
        if let Some(warning) = url_warning(name, url) {
            plan.warnings.push(format!("{origin}: {warning}"));
        }
        let mut secret_headers = Vec::new();
        for (key, value) in pairs("headers") {
            plan.secrets.push(ImportedSecret {
                server: name.clone(),
                name: key.clone(),
                value: Secret::from(value),
            });
            secret_headers.push(key);
        }
        Transport::Http {
            url: url.to_owned(),
            headers: BTreeMap::new(),
            secret_headers,
        }
    } else {
        plan.warnings.push(format!(
            "{origin}: server {name} has neither a command nor a URL; skipped"
        ));
        return None;
    };
    let mut spec = ServerSpec::new(name.clone(), transport);
    spec.policy = default_policy(&spec);
    spec.enabled = !disabled;
    Some(spec)
}

/// Maps a name to the [`ServerName`] alphabet: lowercase, anything else becomes `-`.
pub(crate) fn normalize_name(raw: &str) -> Option<ServerName> {
    let mut name = String::new();
    for c in raw.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            c
        } else {
            '-'
        };
        if !(c == '-' && name.ends_with('-')) {
            name.push(c);
        }
    }
    let name: String = name.trim_matches('-').chars().take(64).collect();
    ServerName::new(name.trim_end_matches('-')).ok()
}

/// Words in a server's name or command that mark it as stateful, and the policy they get.
///
/// A browser or devtools session belongs to one agent at a time (`exclusive`); messaging and
/// desktop-automation servers can be shared but must not run two actions at once (`serial`).
/// Everything else is `parallel`.
const POLICY_HINTS: &[(&str, Policy)] = &[
    ("playwright", Policy::Exclusive),
    ("puppeteer", Policy::Exclusive),
    ("browser", Policy::Exclusive),
    ("devtools", Policy::Exclusive),
    ("chrome", Policy::Exclusive),
    ("selenium", Policy::Exclusive),
    ("telegram", Policy::Serial),
    ("whatsapp", Policy::Serial),
    ("roblox", Policy::Serial),
    ("desktop-commander", Policy::Serial),
    ("computer-use", Policy::Serial),
];

/// The default policy for an imported server, from [`POLICY_HINTS`].
pub(crate) fn default_policy(spec: &ServerSpec) -> Policy {
    default_policy_with_hint(spec, "")
}

pub(crate) fn default_policy_with_hint(spec: &ServerSpec, hint: &str) -> Policy {
    let mut haystack = format!("{} {hint}", spec.name);
    if let Transport::Stdio { command, args, .. } = &spec.transport {
        haystack.push(' ');
        haystack.push_str(command);
        for arg in args {
            haystack.push(' ');
            haystack.push_str(arg);
        }
    }
    let haystack = haystack.to_ascii_lowercase();
    POLICY_HINTS
        .iter()
        .find(|(word, _)| haystack.contains(word))
        .map_or(Policy::Parallel, |(_, policy)| *policy)
}

const CREDENTIAL_WORDS: &[&str] = &[
    "token", "api-key", "apikey", "api_key", "secret", "password", "passwd", "bearer", "auth",
];
const TOKEN_PREFIXES: &[&str] = &["ghp_", "github_pat_", "sk-", "xoxb-", "xoxp-", "glpat-"];
const KEY_QUERY: &[&str] = &[
    "key=",
    "token=",
    "api_key=",
    "apikey=",
    "access_token=",
    "secret=",
    "password=",
];

/// Warnings for arguments that look like they carry a credential. They name the argument's
/// position and the flag, never the value.
pub(crate) fn credential_warnings(name: &ServerName, args: &[String]) -> Vec<String> {
    let mut warnings = Vec::new();
    for (index, arg) in args.iter().enumerate() {
        let lower = arg.to_ascii_lowercase();
        let flag = lower.split('=').next().unwrap_or_default();
        if [
            "authorization:",
            "proxy-authorization:",
            "x-api-key:",
            "cookie:",
        ]
        .iter()
        .any(|header| lower.contains(header))
        {
            warnings.push(format!("server {name}: argument {} contains a credential header; put its value in a secret instead", index + 1));
            continue;
        }
        let flagged =
            flag.starts_with('-') && CREDENTIAL_WORDS.iter().any(|word| flag.contains(word));
        let raw_token = TOKEN_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix));
        if flagged {
            let shown: String = flag
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .take(40)
                .collect();
            warnings.push(format!(
                "server {name}: argument {} ({shown}) looks like it carries a credential; move it \
                 into a secret environment variable",
                index + 1
            ));
        } else if raw_token {
            warnings.push(format!(
                "server {name}: argument {} looks like a raw access token; move it into a secret \
                 environment variable",
                index + 1
            ));
        } else if lower.contains("://")
            && let Some(warning) = url_warning(name, arg)
        {
            warnings.push(warning);
        }
    }
    warnings
}

/// A warning for a URL with credentials in its user info or query.
pub(crate) fn url_warning(name: &ServerName, url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let after_scheme = lower
        .split_once("://")
        .map_or(lower.as_str(), |(_, rest)| rest);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.contains('@') {
        return Some(format!(
            "server {name}: a URL carries user credentials; move them into a secret header"
        ));
    }
    let query = lower.split_once('?').map(|(_, query)| query)?;
    query
        .split('&')
        .any(|pair| KEY_QUERY.iter().any(|key| pair.starts_with(key)))
        .then(|| {
            format!("server {name}: a URL carries a key in its query; move it into a secret header")
        })
}

/// Adds the planned servers to `config` and writes their secrets to `sink`.
///
/// Servers whose name `config` already has are left out, and so are their secrets. The
/// configuration is validated afterwards.
///
/// # Errors
///
/// [`Error::SecretWrite`] if the store refuses a secret (servers added before stay added;
/// call again after fixing the store, existing names are skipped), [`Error::Config`] if the
/// result is inconsistent.
pub fn apply_import(
    plan: ImportPlan,
    config: &mut McpConfig,
    sink: &dyn SecretSink,
) -> Result<ImportReport> {
    let mut report = ImportReport::default();
    for spec in plan.servers {
        if config
            .servers
            .iter()
            .any(|existing| existing.name == spec.name)
        {
            report.skipped.push(spec.name);
        } else {
            report.added.push(spec.name.clone());
            config.servers.push(spec);
        }
    }
    for secret in plan.secrets {
        if !report.added.contains(&secret.server) {
            continue;
        }
        sink.put(&secret.server, &secret.name, &secret.value)
            .map_err(|err| Error::SecretWrite {
                server: secret.server.clone(),
                name: secret.name.clone(),
                message: err.to_string(),
            })?;
        report.secrets_written += 1;
    }
    config.validate()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::{MemorySecrets, SecretSource};

    // Hand-written fixtures; every value is fake.
    const CLAUDE_JSON: &str = r#"{
        "numStartups": 3,
        "mcpServers": {
            "Context7": {"type": "http", "url": "https://docs.example.test/mcp",
                         "headers": {"X-Api-Key": "fake-key-1"}},
            "fs": {"type": "stdio", "command": "npx", "args": ["-y", "fs-mcp", "C:\\work"],
                   "env": {"FS_MODE": "fake-mode"}},
            "tg": {"type": "http", "url": "http://127.0.0.1:8770/telegram/mcp"},
            "lost": {"type": "http", "url": "http://localhost:8770/nowhere/mcp"},
            "old-sse": {"type": "sse", "url": "https://sse.example.test/sse"}
        },
        "projects": {
            "C:\\Projects\\a.b": {
                "mcpServers": {
                    "fs": {"command": "other-fs"},
                    "Chrome DevTools!": {"command": "npx", "args": ["chrome-devtools-mcp", "--api-key=fake-123"]}
                },
                "disabledMcpServers": ["fs"]
            }
        }
    }"#;

    const MCP_JSON: &str = r#"{"mcpServers": {
        "search": {"command": "search-mcp", "args": ["--url", "https://user:pw@search.example.test/"]}
    }}"#;

    const PROXY_JSON: &str = r#"{
        "mcpProxy": {"baseURL": "http://127.0.0.1:8770", "addr": "127.0.0.1:8770",
                     "name": "proxy", "version": "1", "type": "streamable-http",
                     "options": {"panicIfInvalid": false}},
        "mcpServers": {
            "telegram": {"command": "tg-mcp", "args": ["serve"], "env": {"TG_TOKEN": "fake-tg-token"},
                         "timeout": "60s"},
            "memory": {"command": "memory-mcp", "args": [], "timeout": "30s",
                       "options": {"disabled": true}}
        }
    }"#;

    fn sources(with_proxy: bool) -> Vec<ImportSource> {
        let mut sources = vec![
            ImportSource {
                label: "claude.json".into(),
                kind: SourceKind::ClaudeJson,
                text: CLAUDE_JSON.into(),
            },
            ImportSource {
                label: ".mcp.json".into(),
                kind: SourceKind::McpJson,
                text: MCP_JSON.into(),
            },
        ];
        if with_proxy {
            sources.push(ImportSource {
                label: "proxy.json".into(),
                kind: SourceKind::McpProxy,
                text: PROXY_JSON.into(),
            });
        }
        sources
    }

    fn names(plan: &ImportPlan) -> Vec<&str> {
        plan.servers.iter().map(|spec| spec.name.as_str()).collect()
    }

    fn spec<'a>(plan: &'a ImportPlan, name: &str) -> &'a ServerSpec {
        plan.servers
            .iter()
            .find(|spec| spec.name.as_str() == name)
            .unwrap()
    }

    #[test]
    fn plan_should_collect_servers_first_source_wins() {
        let plan = plan_import(&sources(true)).unwrap();
        assert_eq!(
            names(&plan),
            [
                "context7",
                "fs",
                "tg",
                "chrome-devtools",
                "search",
                "memory",
                "telegram"
            ]
        );
        // The project's `fs` lost to the top-level one, with a warning naming both.
        let collision = plan
            .warnings
            .iter()
            .find(|w| w.contains("server fs is already defined"))
            .unwrap();
        assert!(
            collision.contains("project C:\\Projects\\a.b"),
            "{collision}"
        );
        assert!(matches!(
            &spec(&plan, "fs").transport,
            Transport::Stdio { command, .. } if command == "npx"
        ));
    }

    #[test]
    fn env_and_header_values_should_become_secrets_only() {
        let plan = plan_import(&sources(true)).unwrap();
        let Transport::Stdio {
            env, secret_env, ..
        } = &spec(&plan, "fs").transport
        else {
            panic!("fs is stdio")
        };
        assert!(env.is_empty());
        assert_eq!(secret_env, &["FS_MODE"]);
        let Transport::Http {
            headers,
            secret_headers,
            ..
        } = &spec(&plan, "context7").transport
        else {
            panic!("context7 is http")
        };
        assert!(headers.is_empty());
        assert_eq!(secret_headers, &["X-Api-Key"]);

        let config = McpConfig {
            servers: plan.servers.clone(),
            profiles: Vec::new(),
        };
        let toml = toml::to_string(&config).unwrap();
        for fake in ["fake-key-1", "fake-mode", "fake-tg-token"] {
            assert!(!toml.contains(fake), "{fake} leaked into the config");
        }
        // Arguments are imported as they are (with a warning), so only env and header values
        // are checked here.
        let debug = format!("{plan:?}");
        for fake in ["fake-key-1", "fake-mode", "fake-tg-token"] {
            assert!(!debug.contains(fake), "{fake} leaked into Debug");
        }
        let secret = plan
            .secrets
            .iter()
            .find(|s| s.server.as_str() == "fs" && s.name == "FS_MODE")
            .unwrap();
        assert_eq!(secret.value.expose_str(), Some("fake-mode"));
    }

    #[test]
    fn proxy_pointer_should_resolve_to_the_real_server_or_be_skipped() {
        let plan = plan_import(&sources(true)).unwrap();
        let Transport::Stdio {
            command,
            secret_env,
            ..
        } = &spec(&plan, "tg").transport
        else {
            panic!("tg must resolve to the proxy's stdio server")
        };
        assert_eq!(command, "tg-mcp");
        assert_eq!(secret_env, &["TG_TOKEN"]);
        assert!(!names(&plan).contains(&"lost"));
        assert!(
            plan.warnings
                .iter()
                .any(|w| w.contains("lost") && w.contains("old MCP proxy"))
        );
        // Nothing imported still points at the old proxy.
        for spec in &plan.servers {
            if let Transport::Http { url, .. } = &spec.transport {
                assert!(!url.contains(":8770"), "{url}");
            }
        }

        let without = plan_import(&sources(false)).unwrap();
        assert!(!names(&without).contains(&"tg"));
        assert!(
            without
                .warnings
                .iter()
                .any(|w| w.contains("server tg points at the old"))
        );
    }

    #[test]
    fn suspicious_arguments_and_urls_should_warn_without_values() {
        let plan = plan_import(&sources(true)).unwrap();
        let joined = plan.warnings.join("\n");
        assert!(
            joined.contains("chrome-devtools: argument 2 (--api-key)"),
            "{joined}"
        );
        assert!(
            joined.contains("server search: a URL carries user credentials"),
            "{joined}"
        );
        assert!(
            joined.contains("old-sse") && joined.contains("SSE"),
            "{joined}"
        );
        for fake in ["fake-123", "user:pw", "pw@"] {
            assert!(!joined.contains(fake), "{fake} leaked into a warning");
        }
    }

    #[test]
    fn policies_and_disabled_flags_should_follow_the_hints() {
        let plan = plan_import(&sources(true)).unwrap();
        assert_eq!(spec(&plan, "chrome-devtools").policy, Policy::Exclusive);
        assert_eq!(spec(&plan, "telegram").policy, Policy::Serial);
        assert_eq!(spec(&plan, "tg").policy, Policy::Serial);
        assert_eq!(spec(&plan, "fs").policy, Policy::Parallel);
        assert!(!spec(&plan, "memory").enabled);
        assert!(spec(&plan, "fs").enabled);
    }

    #[test]
    fn names_should_be_normalized() {
        let name = |raw: &str| normalize_name(raw).map(|n| n.to_string());
        assert_eq!(name("Chrome DevTools!").as_deref(), Some("chrome-devtools"));
        assert_eq!(name("a__b").as_deref(), Some("a__b"));
        assert_eq!(name("ünïcode").as_deref(), Some("n-code"));
        assert_eq!(name("!!!"), None);
        assert_eq!(name(&"x".repeat(100)).map(|n| n.len()), Some(64));
    }

    #[test]
    fn proxy_target_should_match_only_the_old_proxy() {
        assert_eq!(
            proxy_target("http://127.0.0.1:8770/tg/mcp", 8770).as_deref(),
            Some("tg")
        );
        assert_eq!(
            proxy_target("http://localhost:8770/tg/sse", 8770).as_deref(),
            Some("tg")
        );
        assert_eq!(proxy_target("http://127.0.0.1:9999/tg/mcp", 8770), None);
        assert_eq!(proxy_target("https://example.test:8770/tg/mcp", 8770), None);
        assert_eq!(proxy_target("http://127.0.0.1:8770/a/b/mcp", 8770), None);
    }

    #[test]
    fn apply_should_merge_new_servers_and_write_their_secrets() {
        let plan = plan_import(&sources(true)).unwrap();
        let existing = plan.servers[1].clone(); // fs
        let mut config = McpConfig {
            servers: vec![existing],
            profiles: Vec::new(),
        };
        let sink = MemorySecrets::new();
        let report = apply_import(plan, &mut config, &sink).unwrap();
        assert_eq!(report.skipped, [ServerName::new("fs").unwrap()]);
        assert_eq!(report.added.len(), 6);
        assert_eq!(config.servers.len(), 7);
        let tg = ServerName::new("tg").unwrap();
        assert_eq!(
            sink.get(&tg, "TG_TOKEN").unwrap().unwrap().expose_str(),
            Some("fake-tg-token")
        );
        // The skipped server's secrets were not written.
        assert!(
            sink.get(&ServerName::new("fs").unwrap(), "FS_MODE")
                .unwrap()
                .is_none()
        );
        assert_eq!(report.secrets_written, sink.names().len());
    }

    #[test]
    fn files_layer_should_warn_about_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let mcp = dir.path().join(".mcp.json");
        std::fs::write(&mcp, MCP_JSON).unwrap();
        let plan = import_from_files(&ImportSources {
            claude_json: Some(dir.path().join("absent.json")),
            mcp_json: vec![mcp],
            mcp_proxy: None,
        })
        .unwrap();
        assert_eq!(names(&plan), ["search"]);
        assert!(plan.warnings[0].contains("absent.json does not exist"));
    }

    #[test]
    fn malformed_json_should_be_a_parse_error_without_content() {
        let err = plan_import(&[ImportSource {
            label: "bad.json".into(),
            kind: SourceKind::McpJson,
            text: "{\"mcpServers\": {\"x\": \"fake-secret".into(),
        }])
        .unwrap_err()
        .to_string();
        assert!(err.contains("bad.json"));
        assert!(!err.contains("fake-secret"));
    }
}
