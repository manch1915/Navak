//! Importing the MCP servers Claude Code (and Codex) already run, with their scopes, into
//! Navak's `mcp.toml`.
//!
//! Sources, in this order (an earlier definition of a user-wide name wins):
//!
//! 1. `~/.claude.json`, top-level `mcpServers`: user scope.
//! 2. Enabled user-scope Claude Code plugins: `.mcp.json` at the plugin root and an inline
//!    `mcpServers` map in `.claude-plugin/plugin.json`, `${CLAUDE_PLUGIN_ROOT}` resolved.
//! 3. `~/.codex/config.toml`, `[mcp_servers.*]`: user scope.
//! 4. `~/.claude.json`, `projects[<folder>].mcpServers` (local scope) and `<folder>/.mcp.json`
//!    (project scope): bound to that folder. A `.mcp.json` server is imported only when the
//!    owner approved it in Claude Code (`enabledMcpjsonServers` or
//!    `enableAllProjectMcpServers`): the file may come from a cloned repository.
//!
//! What cannot work through the gateway is not imported and is listed with the reason:
//! servers that sign in with OAuth (Claude Code holds that token and Navak does not read it),
//! claude.ai connectors, SSE servers, commands that do not resolve, definitions that would
//! put a credential into `mcp.toml`.
//!
//! Secrets: every `env` value and header value is a secret unless it is plainly a setting
//! (a boolean, a short number, a log level, an encoding, an absolute path under a path-like
//! name). Secret values only travel as [`Secret`] to a [`SecretSink`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use navak_core::mcp::{ALL_PROFILE, McpConfig, Profile, ServerName, ServerSpec, Transport};
use serde_json::{Map, Value};

use crate::edit::{check_server_spec, looks_like_token, names_a_secret};
use crate::import::{OLD_PROXY_PORT, default_policy_with_hint, normalize_name, proxy_target};
use crate::secret::Secret;
use crate::{Error, Result};

/// Prefix of the profile made for a project's servers.
pub const PROJECT_PROFILE_PREFIX: &str = "claude-";
/// Suffix of a server renamed because Navak already has another server of its name.
pub const CLASH_SUFFIX: &str = "-claude";

/// Where the import reads from. `None` skips a source.
#[derive(Debug, Clone, Default)]
pub struct ClaudeSources {
    /// `~/.claude.json`.
    pub claude_json: Option<PathBuf>,
    /// `~/.claude`: `settings.json` (`enabledPlugins`) and `plugins/installed_plugins.json`.
    pub claude_dir: Option<PathBuf>,
    /// `~/.codex/config.toml`.
    pub codex_config: Option<PathBuf>,
    /// The old `mcp-proxy` `config.json`, to resolve entries that point at that proxy.
    pub mcp_proxy: Option<PathBuf>,
}

impl ClaudeSources {
    /// The current user's files.
    pub fn user_defaults() -> Self {
        let Some(home) = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
        else {
            return Self::default();
        };
        Self {
            claude_json: Some(home.join(".claude.json")),
            claude_dir: Some(home.join(".claude")),
            codex_config: Some(home.join(".codex").join("config.toml")),
            mcp_proxy: None,
        }
    }
}

/// A server the import found and can bring over.
#[derive(Debug)]
pub struct PlannedServer {
    /// The definition, named for Navak; secrets named only.
    pub spec: ServerSpec,
    /// Its name in the source.
    pub source_name: String,
    /// Where it was found (a file, a plugin, a project); never a value.
    pub origin: String,
    /// Whether it is user-wide (every session).
    pub user: bool,
    /// Project folders it belongs to.
    pub projects: Vec<String>,
    /// Secret values by variable or header name; print as redactions.
    pub secrets: Vec<(String, Secret)>,
}

/// A server that is not imported, and why. Holds no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotImported {
    /// Its name in the source.
    pub name: String,
    /// Where it was found.
    pub origin: String,
    /// Why it is left out.
    pub reason: String,
}

/// What the sources hold.
#[derive(Debug, Default)]
pub struct ClaudePlan {
    /// Servers to bring over, deduplicated.
    pub servers: Vec<PlannedServer>,
    /// Servers left out, with the reason.
    pub not_imported: Vec<NotImported>,
    /// Remarks: missing files, ignored settings. Never a value.
    pub warnings: Vec<String>,
}

/// Reads the environment, for `${VAR}` references and the `PATH` search.
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The text of each source file. `None`: the file does not exist.
#[derive(Default)]
pub struct ClaudeTexts {
    /// `~/.claude.json`.
    pub claude_json: Option<String>,
    /// `~/.claude/settings.json`.
    pub settings: Option<String>,
    /// `~/.claude/plugins/installed_plugins.json`.
    pub installed_plugins: Option<String>,
    /// `~/.codex/config.toml`.
    pub codex_config: Option<String>,
    /// The old proxy's `config.json`.
    pub mcp_proxy: Option<String>,
}

impl std::fmt::Debug for ClaudeTexts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The texts hold secret values.
        f.debug_struct("ClaudeTexts").finish_non_exhaustive()
    }
}

fn read_optional(path: Option<&Path>) -> Result<Option<String>> {
    let Some(path) = path else {
        return Ok(None);
    };
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::File {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Reads the files of `sources` and plans the import against the process environment.
///
/// # Errors
///
/// [`Error::File`] if a file exists but cannot be read, [`Error::Parse`] if `~/.claude.json`
/// is not a JSON object.
pub fn plan_claude_import(sources: &ClaudeSources) -> Result<ClaudePlan> {
    let dir = sources.claude_dir.as_deref();
    let texts = ClaudeTexts {
        claude_json: read_optional(sources.claude_json.as_deref())?,
        settings: read_optional(dir.map(|dir| dir.join("settings.json")).as_deref())?,
        installed_plugins: read_optional(
            dir.map(|dir| dir.join("plugins").join("installed_plugins.json"))
                .as_deref(),
        )?,
        codex_config: read_optional(sources.codex_config.as_deref())?,
        mcp_proxy: read_optional(sources.mcp_proxy.as_deref())?,
    };
    let env = |name: &str| std::env::var(name).ok();
    let mut plan = plan_from_texts(&texts, &env)?;
    if texts.claude_json.is_none()
        && let Some(path) = &sources.claude_json
    {
        plan.warnings
            .insert(0, format!("{} does not exist", path.display()));
    }
    Ok(plan)
}

/// One definition as found, with what it needs to be understood.
struct Entry<'a> {
    raw_name: &'a str,
    entry: &'a Map<String, Value>,
    origin: String,
    /// Folder relative paths resolve against; also the working folder of a project's
    /// servers.
    base: Option<PathBuf>,
    /// `${CLAUDE_PLUGIN_ROOT}` of a plugin.
    plugin_root: Option<PathBuf>,
    /// The project folder, for project scope.
    project: Option<String>,
}

struct Planner<'a> {
    env: EnvLookup<'a>,
    proxy: Option<(u16, Map<String, Value>)>,
    plan: ClaudePlan,
}

/// Plans the import from file contents. Paths found inside (project folders, plugin
/// folders, commands) are checked on disk.
///
/// # Errors
///
/// [`Error::Parse`] if `~/.claude.json` is not a JSON object.
pub fn plan_from_texts(texts: &ClaudeTexts, env: EnvLookup<'_>) -> Result<ClaudePlan> {
    let parse = |label: &str, text: &str| -> Result<Map<String, Value>> {
        let value: Value = serde_json::from_str(text).map_err(|err| Error::Parse {
            path: PathBuf::from(label),
            message: format!(
                "not valid JSON: line {}, column {}",
                err.line(),
                err.column()
            ),
        })?;
        match value {
            Value::Object(map) => Ok(map),
            _ => Err(Error::Parse {
                path: PathBuf::from(label),
                message: "the top level is not a JSON object".into(),
            }),
        }
    };
    let root = match &texts.claude_json {
        Some(text) => parse("~/.claude.json", text)?,
        None => Map::new(),
    };
    let mut planner = Planner {
        env,
        proxy: None,
        plan: ClaudePlan::default(),
    };
    if let Some(text) = &texts.mcp_proxy {
        match parse("mcp-proxy config.json", text) {
            Ok(proxy) => {
                let port = proxy
                    .get("mcpProxy")
                    .and_then(|settings| settings.get("addr"))
                    .and_then(Value::as_str)
                    .and_then(|addr| addr.rsplit(':').next())
                    .and_then(|port| port.parse().ok())
                    .unwrap_or(OLD_PROXY_PORT);
                let servers = proxy
                    .get("mcpServers")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                planner.proxy = Some((port, servers));
            }
            Err(err) => planner.plan.warnings.push(err.to_string()),
        }
    }

    // 1. User scope.
    for (name, entry) in sorted_entries(root.get("mcpServers")) {
        planner.add(Entry {
            raw_name: name,
            entry,
            origin: "~/.claude.json".into(),
            base: None,
            plugin_root: None,
            project: None,
        });
    }
    // 2. Plugins.
    planner.plugins(texts);
    // 3. Codex.
    if let Some(text) = &texts.codex_config {
        planner.codex(text);
    }
    // 4. Projects.
    if let Some(projects) = root.get("projects").and_then(Value::as_object) {
        let mut projects: Vec<_> = projects.iter().collect();
        projects.sort_by(|a, b| a.0.cmp(b.0));
        for (folder, settings) in projects {
            planner.project(folder, settings);
        }
    }
    Ok(planner.plan)
}

/// The entries of an `mcpServers` map, sorted by name (the order of a JSON object depends
/// on build features).
fn sorted_entries(servers: Option<&Value>) -> Vec<(&str, &Map<String, Value>)> {
    let mut entries: Vec<_> = servers
        .and_then(Value::as_object)
        .map(|servers| {
            servers
                .iter()
                .filter_map(|(name, entry)| Some((name.as_str(), entry.as_object()?)))
                .collect()
        })
        .unwrap_or_default();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    entries
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

impl Planner<'_> {
    fn skip(&mut self, name: &str, origin: &str, reason: impl Into<String>) {
        self.plan.not_imported.push(NotImported {
            name: name.to_owned(),
            origin: origin.to_owned(),
            reason: reason.into(),
        });
    }

    fn plugins(&mut self, texts: &ClaudeTexts) {
        let (Some(settings), Some(installed)) = (&texts.settings, &texts.installed_plugins) else {
            return;
        };
        let (Ok(Value::Object(settings)), Ok(Value::Object(installed))) = (
            serde_json::from_str::<Value>(settings),
            serde_json::from_str::<Value>(installed),
        ) else {
            self.plan
                .warnings
                .push("Claude Code's plugin files are not readable JSON; plugins skipped".into());
            return;
        };
        let enabled = settings
            .get("enabledPlugins")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let Some(plugins) = installed.get("plugins").and_then(Value::as_object) else {
            return;
        };
        let mut plugins: Vec<_> = plugins.iter().collect();
        plugins.sort_by(|a, b| a.0.cmp(b.0));
        for (id, installs) in plugins {
            if enabled.get(id).and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let installs = installs.as_array().cloned().unwrap_or_default();
            let Some(root) = installs.iter().find_map(|install| {
                (install.get("scope").and_then(Value::as_str) == Some("user"))
                    .then(|| install.get("installPath").and_then(Value::as_str))
                    .flatten()
                    .map(PathBuf::from)
            }) else {
                continue;
            };
            let origin = format!("plugin {id}");
            let mut maps: Vec<Map<String, Value>> = Vec::new();
            if let Ok(text) = std::fs::read_to_string(root.join(".mcp.json")) {
                match serde_json::from_str::<Value>(&text) {
                    Ok(Value::Object(map)) => match map.get("mcpServers") {
                        Some(Value::Object(servers)) => maps.push(servers.clone()),
                        _ => maps.push(map),
                    },
                    _ => self.skip(id, &origin, "its .mcp.json is not readable JSON"),
                }
            }
            if let Ok(text) =
                std::fs::read_to_string(root.join(".claude-plugin").join("plugin.json"))
                && let Ok(Value::Object(manifest)) = serde_json::from_str::<Value>(&text)
            {
                match manifest.get("mcpServers") {
                    None => {}
                    Some(Value::Object(servers)) => maps.push(servers.clone()),
                    Some(_) => self.skip(
                        id,
                        &origin,
                        "its plugin.json names MCP servers in a form Navak does not read (a \
                         file, a bundle or a list); add them by hand",
                    ),
                }
            }
            for map in maps {
                let value = Value::Object(map);
                for (name, entry) in sorted_entries(Some(&value)) {
                    self.add(Entry {
                        raw_name: name,
                        entry,
                        origin: origin.clone(),
                        base: Some(root.clone()),
                        plugin_root: Some(root.clone()),
                        project: None,
                    });
                }
            }
        }
    }

    fn codex(&mut self, text: &str) {
        let origin = "~/.codex/config.toml";
        let Ok(root) = toml::from_str::<toml::Table>(text) else {
            self.plan
                .warnings
                .push(format!("{origin} is not valid TOML; skipped"));
            return;
        };
        let Some(servers) = root.get("mcp_servers").and_then(toml::Value::as_table) else {
            return;
        };
        let mut converted = Map::new();
        for (name, table) in servers {
            let Ok(Value::Object(raw)) = serde_json::to_value(table) else {
                continue;
            };
            if raw.contains_key("enabled_tools") || raw.contains_key("disabled_tools") {
                self.skip(
                    name,
                    origin,
                    "its tool restrictions cannot be preserved by this gateway",
                );
                continue;
            }
            let mut entry = Map::new();
            for key in ["command", "args", "env", "cwd", "url"] {
                if let Some(value) = raw.get(key) {
                    entry.insert(key.into(), value.clone());
                }
            }
            let mut headers = raw
                .get("http_headers")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(var) = raw.get("bearer_token_env_var").and_then(Value::as_str) {
                headers.insert(
                    "Authorization".into(),
                    Value::String(format!("Bearer ${{{var}}}")),
                );
            }
            if let Some(map) = raw.get("env_http_headers").and_then(Value::as_object) {
                for (header, var) in map {
                    if let Some(var) = var.as_str() {
                        headers.insert(header.clone(), Value::String(format!("${{{var}}}")));
                    }
                }
            }
            if !headers.is_empty() {
                entry.insert("headers".into(), Value::Object(headers));
            }
            if raw.get("enabled").and_then(Value::as_bool) == Some(false) {
                entry.insert("disabled".into(), Value::Bool(true));
            }
            if raw.contains_key("env_vars") {
                self.plan.warnings.push(format!(
                    "{origin}: server {name} passes variables through (env_vars); Navak does not, \
                     set them as secrets if it needs them"
                ));
            }
            converted.insert(name.clone(), Value::Object(entry));
        }
        let value = Value::Object(converted);
        for (name, entry) in sorted_entries(Some(&value)) {
            self.add(Entry {
                raw_name: name,
                entry,
                origin: origin.into(),
                base: None,
                plugin_root: None,
                project: None,
            });
        }
    }

    fn project(&mut self, folder: &str, settings: &Value) {
        let local = sorted_entries(settings.get("mcpServers"));
        let dir = PathBuf::from(folder);
        let mcp_json = std::fs::read_to_string(dir.join(".mcp.json")).ok();
        if local.is_empty() && mcp_json.is_none() {
            return;
        }
        let origin = format!("~/.claude.json (project {folder})");
        if !dir.is_dir() {
            for (name, _) in &local {
                self.skip(name, &origin, "the project folder no longer exists");
            }
            return;
        }
        let disabled = string_list(settings.get("disabledMcpServers"));
        for (name, entry) in local {
            if disabled.iter().any(|off| off == name) {
                self.skip(
                    name,
                    &origin,
                    "switched off for this project in Claude Code",
                );
                continue;
            }
            self.add(Entry {
                raw_name: name,
                entry,
                origin: origin.clone(),
                base: Some(dir.clone()),
                plugin_root: None,
                project: Some(folder.to_owned()),
            });
        }
        let Some(text) = mcp_json else {
            return;
        };
        let origin = format!("{}", dir.join(".mcp.json").display());
        let root = match serde_json::from_str::<Value>(&text) {
            Ok(root) => root,
            Err(_) => {
                self.plan
                    .warnings
                    .push(format!("{origin} is not valid JSON; skipped"));
                return;
            }
        };
        let approved = string_list(settings.get("enabledMcpjsonServers"));
        let refused = string_list(settings.get("disabledMcpjsonServers"));
        let all = settings
            .get("enableAllProjectMcpServers")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        for (name, entry) in sorted_entries(root.get("mcpServers")) {
            if refused.iter().chain(&disabled).any(|off| off == name) {
                self.skip(name, &origin, "refused for this project in Claude Code");
                continue;
            }
            if !all && !approved.iter().any(|on| on == name) {
                self.skip(
                    name,
                    &origin,
                    "never approved in Claude Code; a project's .mcp.json may come from a \
                     cloned repository",
                );
                continue;
            }
            self.add(Entry {
                raw_name: name,
                entry,
                origin: origin.clone(),
                base: Some(dir.clone()),
                plugin_root: None,
                project: Some(folder.to_owned()),
            });
        }
    }

    /// Converts one entry and adds it to the plan, merging it with an equal definition.
    fn add(&mut self, item: Entry<'_>) {
        let converted = match self.convert(&item) {
            Ok(converted) => converted,
            Err(reason) => {
                self.skip(item.raw_name, &item.origin, reason);
                return;
            }
        };
        let (mut spec, secrets) = converted;
        if let Some(known) = self
            .plan
            .servers
            .iter_mut()
            .find(|known| known.spec.name == spec.name)
        {
            // Secret values live outside the transport. Two projects can use the
            // same endpoint and header names with different accounts.
            if known.spec.transport == spec.transport
                && known.spec.enabled == spec.enabled
                && known.secrets.len() == secrets.len()
                && known
                    .secrets
                    .iter()
                    .zip(&secrets)
                    .all(|(a, b)| a.0 == b.0 && a.1.expose() == b.1.expose())
            {
                match &item.project {
                    Some(project) => {
                        if !known.projects.contains(project) {
                            known.projects.push(project.clone());
                        }
                    }
                    None => known.user = true,
                }
                return;
            }
            let first = known.origin.clone();
            let Some(project) = &item.project else {
                self.skip(
                    item.raw_name,
                    &item.origin,
                    format!("{first} defines a server of this name differently; kept that one"),
                );
                return;
            };
            let renamed = project_slug(project)
                .and_then(|slug| suffixed(&spec.name, &format!("-{slug}")))
                .filter(|renamed| {
                    !self
                        .plan
                        .servers
                        .iter()
                        .any(|known| known.spec.name == *renamed)
                });
            let Some(renamed) = renamed else {
                self.skip(
                    item.raw_name,
                    &item.origin,
                    format!("{first} defines a server of this name differently"),
                );
                return;
            };
            spec.name = renamed;
        }
        let user = item.project.is_none();
        self.plan.servers.push(PlannedServer {
            spec,
            source_name: item.raw_name.to_owned(),
            origin: item.origin.clone(),
            user,
            projects: item.project.clone().into_iter().collect(),
            secrets,
        });
    }

    /// The definition for Navak and its secret values, or why it cannot be imported.
    #[allow(clippy::type_complexity)]
    fn convert(
        &self,
        item: &Entry<'_>,
    ) -> std::result::Result<(ServerSpec, Vec<(String, Secret)>), String> {
        let name = normalize_name(item.raw_name)
            .ok_or_else(|| "its name has no characters Navak can use".to_owned())?;
        let entry = item.entry;
        // Header and environment order is immaterial to server identity and to the preview.
        let ordered_settings = |field: &str| {
            entry
                .get(field)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .collect::<BTreeMap<_, _>>()
        };
        if entry.contains_key("oauth") {
            return Err(oauth_reason());
        }
        let kind = entry
            .get("type")
            .or_else(|| entry.get("transportType"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let disabled = entry
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || entry
                .get("options")
                .and_then(|options| options.get("disabled"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let expand =
            |text: &str, secret: bool| expand(text, item.plugin_root.as_deref(), self.env, secret);
        let mut hint = String::new();
        let mut secrets = Vec::new();

        let transport = if let Some(url) = entry
            .get("url")
            .and_then(Value::as_str)
            .filter(|_| !entry.contains_key("command"))
        {
            let url = expand(url, false)?;
            let port = self
                .proxy
                .as_ref()
                .map_or(OLD_PROXY_PORT, |(port, _)| *port);
            if let Some(target) = proxy_target(&url, port) {
                let Some(real) = self
                    .proxy
                    .as_ref()
                    .and_then(|(_, servers)| servers.get(&target))
                    .and_then(Value::as_object)
                else {
                    return Err(format!(
                        "it points at the old MCP proxy (its server {target:?}); give the proxy's \
                         config.json (--mcp-proxy) to import the server behind it"
                    ));
                };
                // The real server, under the name Claude Code knows it by.
                let inner = Entry {
                    raw_name: item.raw_name,
                    entry: real,
                    origin: item.origin.clone(),
                    base: None,
                    plugin_root: None,
                    project: item.project.clone(),
                };
                let resolved = Planner {
                    env: self.env,
                    proxy: None,
                    plan: ClaudePlan::default(),
                };
                let (mut spec, secrets) = resolved.convert(&inner)?;
                spec.policy = default_policy_with_hint(&spec, &target);
                spec.enabled = spec.enabled && !disabled;
                return Ok((spec, secrets));
            }
            if kind == "sse" {
                return Err(
                    "it uses the SSE transport, which the gateway does not speak upstream".into(),
                );
            }
            let host = url_host(&url);
            if host.ends_with("anthropic.com") || host.ends_with("claude.ai") {
                return Err(
                    "a claude.ai connector: it lives in the Claude account, Navak cannot reach it"
                        .into(),
                );
            }
            let raw_headers = ordered_settings("headers");
            if raw_headers.is_empty() && !is_loopback(&host) {
                return Err(oauth_reason());
            }
            let mut headers = BTreeMap::new();
            let mut secret_headers = Vec::new();
            for (key, value) in raw_headers {
                let value = expand(&plain_text(value), true)?;
                if plain_setting(key, &value) && !is_credential_header(key) {
                    headers.insert(key.clone(), value);
                } else {
                    secret_headers.push(key.clone());
                    secrets.push((key.clone(), Secret::from(value)));
                }
            }
            Transport::Http {
                url,
                headers,
                secret_headers,
            }
        } else if let Some(command) = entry.get("command").and_then(Value::as_str) {
            let command = expand(command, false)?;
            let args = string_list(entry.get("args"))
                .iter()
                .map(|arg| expand(arg, false))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let cwd = match entry.get("cwd").and_then(Value::as_str) {
                Some(cwd) => {
                    let cwd = PathBuf::from(expand(cwd, false)?);
                    Some(match (&item.base, cwd.is_absolute()) {
                        (Some(base), false) => base.join(cwd),
                        _ => cwd,
                    })
                }
                None => item.project.as_ref().and(item.base.clone()),
            };
            let command =
                resolve_command(&command, cwd.as_deref().or(item.base.as_deref()), self.env)?;
            let mut env = BTreeMap::new();
            let mut secret_env = Vec::new();
            for (key, value) in ordered_settings("env") {
                let value = expand(&plain_text(value), true)?;
                if plain_setting(key, &value) {
                    env.insert(key.clone(), value);
                } else {
                    secret_env.push(key.clone());
                    secrets.push((key.clone(), Secret::from(value)));
                }
            }
            hint.clone_from(&command);
            Transport::Stdio {
                command,
                args,
                cwd,
                env,
                secret_env,
            }
        } else {
            return Err("it has neither a command nor a URL".into());
        };
        let mut spec = ServerSpec::new(name, transport);
        spec.policy = default_policy_with_hint(&spec, &hint);
        spec.enabled = !disabled;
        check_server_spec(&spec).map_err(|err| err.to_string())?;
        Ok((spec, secrets))
    }
}

fn oauth_reason() -> String {
    "it signs in with OAuth (or has no credentials in its definition): Claude Code holds that \
     token and Navak does not read it; add it by hand with a key if it has one"
        .into()
}

/// A JSON value as text: strings as they are, anything else as JSON.
fn plain_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Expands `${VAR}` and `${VAR:-default}` as Claude Code does. In a place `mcp.toml` shows
/// (`secret` false) a reference to a variable whose name says it is a credential is refused.
fn expand(
    text: &str,
    plugin_root: Option<&Path>,
    env: EnvLookup<'_>,
    secret: bool,
) -> std::result::Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let reference = &after[..end];
        let (var, default) = match reference.split_once(":-") {
            Some((var, default)) => (var, Some(default)),
            None => (reference, None),
        };
        let value = if matches!(var, "CLAUDE_PLUGIN_ROOT") {
            plugin_root.map(|root| root.display().to_string())
        } else {
            env(var)
        };
        let value = match (value, default) {
            (Some(value), _) => value,
            (None, Some(default)) => default.to_owned(),
            (None, None) => {
                return Err(format!(
                    "it needs the environment variable {var}, which is not set"
                ));
            }
        };
        if !secret && (names_a_secret(var) || looks_like_token(&value)) {
            return Err(format!(
                "it puts the credential {var} into its command line or URL, where mcp.toml would \
                 show it; add it by hand with the credential in a secret"
            ));
        }
        out.push_str(&value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The command as Navak will run it: a bare name must be on `PATH` and stays bare; a
/// relative path is made absolute against `base`; every path must exist.
fn resolve_command(
    command: &str,
    base: Option<&Path>,
    env: EnvLookup<'_>,
) -> std::result::Result<String, String> {
    let path = Path::new(command);
    if path.is_absolute() {
        return if path.is_file() {
            Ok(command.to_owned())
        } else {
            Err(format!("its command {command} does not exist"))
        };
    }
    if command.contains(['/', '\\']) {
        return match base
            .map(|base| base.join(path))
            .filter(|full| full.is_file())
        {
            Some(full) => Ok(full.display().to_string()),
            None => Err(format!(
                "its command {command} is a relative path that does not resolve"
            )),
        };
    }
    if on_path(command, env) {
        Ok(command.to_owned())
    } else {
        Err(format!("its command {command} is not found on PATH"))
    }
}

fn on_path(command: &str, env: EnvLookup<'_>) -> bool {
    let Some(path) = env("PATH") else {
        return false;
    };
    let extensions = env("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    let has_extension = Path::new(command).extension().is_some();
    std::env::split_paths(&path).any(|dir| {
        dir.join(command).is_file()
            || (!has_extension
                && extensions
                    .split(';')
                    .filter(|ext| !ext.is_empty())
                    .any(|ext| dir.join(format!("{command}{ext}")).is_file()))
    })
}

fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    host.to_ascii_lowercase()
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1") || host.ends_with(".localhost")
}

fn is_credential_header(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "x-api-key"
    )
}

/// Whether an environment variable or header is plainly a setting, not a credential. When in
/// doubt, it is not.
pub(crate) fn plain_setting(key: &str, value: &str) -> bool {
    if names_a_secret(key) || looks_like_token(value) || value.chars().any(char::is_control) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "0" | "1" | "" | "none"
    ) {
        return true;
    }
    if value.len() <= 6 && value.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return true;
    }
    if matches!(
        lower.as_str(),
        "trace" | "debug" | "info" | "warn" | "warning" | "error" | "critical" | "fatal" | "silent"
    ) {
        return true;
    }
    if matches!(lower.as_str(), "utf-8" | "utf8" | "utf-16") {
        return true;
    }
    let upper = key.to_ascii_uppercase();
    let path_like = [
        "PATH", "DIR", "HOME", "ROOT", "FILE", "FOLDER", "CACHE", "CONFIG",
    ]
    .iter()
    .any(|word| upper.contains(word));
    path_like && Path::new(value).is_absolute() && !value.contains(['?', '=', '@'])
}

/// A project folder's last component as a name fragment.
fn project_slug(folder: &str) -> Option<String> {
    let last = folder
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()?;
    normalize_name(last).map(|name| name.to_string())
}

/// `name` with `suffix`, shortened to fit 64 characters.
fn suffixed(name: &ServerName, suffix: &str) -> Option<ServerName> {
    let keep = 64usize.saturating_sub(suffix.len());
    let base: String = name.as_str().chars().take(keep).collect();
    ServerName::new(format!("{}{suffix}", base.trim_end_matches('-'))).ok()
}

/// What happened to one planned server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeAction {
    /// Added under its own name.
    Added,
    /// Added as `<name>-claude`: Navak has another server of that name.
    Renamed,
    /// Navak already has this definition; nothing changed.
    Present,
}

/// One planned server after the merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedServer {
    /// Its name in Navak.
    pub name: ServerName,
    /// Its name in the source.
    pub source_name: String,
    /// Where it was found.
    pub origin: String,
    /// `stdio` or `http`.
    pub transport: &'static str,
    /// Profiles that serve it: `all` or the default profile for user scope, and the
    /// project's profile.
    pub profiles: Vec<String>,
    /// What happened.
    pub action: MergeAction,
    /// Names of its secret variables and headers.
    pub secrets: Vec<String>,
}

/// The result of [`merge_claude_import`].
#[derive(Debug, Default)]
pub struct ClaudeMerge {
    /// Every planned server, in plan order.
    pub servers: Vec<MergedServer>,
    /// Profiles created or extended.
    pub profiles: Vec<String>,
    /// Servers left out at the merge, with the reason.
    pub not_imported: Vec<NotImported>,
    /// Secret values to store: the added servers' only.
    pub secrets: Vec<(ServerName, String, Secret)>,
}

/// Adds the planned servers to `config`: an equal definition already there is left alone, a
/// different one under the same name makes the import use `<name>-claude`. User-scope
/// servers join `default_profile` (nothing to do for `all`); a project's servers join the
/// profile identified by its folder and path hash. Project-only servers are excluded from `all`.
///
/// # Errors
///
/// [`Error::Config`] if the result is inconsistent; `config` is then unchanged.
pub fn merge_claude_import(
    plan: ClaudePlan,
    config: &mut McpConfig,
    default_profile: &str,
) -> Result<ClaudeMerge> {
    merge_claude_import_with_store(plan, config, default_profile, &crate::NoSecrets)
}

/// Merges an import, reusing a server with credentials only when its stored values match.
///
/// # Errors
/// Returns an error if the credential store cannot be read or the configuration is invalid.
pub fn merge_claude_import_with_store(
    plan: ClaudePlan,
    config: &mut McpConfig,
    default_profile: &str,
    store: &impl crate::SecretSource,
) -> Result<ClaudeMerge> {
    let mut next = config.clone();
    let mut merge = ClaudeMerge::default();
    // Per planned server: user-wide, its projects, its name in Navak.
    let mut placed: Vec<(bool, Vec<String>, Option<ServerName>)> = Vec::new();
    for planned in plan.servers {
        let spec = &planned.spec;
        let project_only = !planned.user;
        let mut candidates = vec![(spec.name.clone(), MergeAction::Added)];
        if let Some(renamed) = suffixed(&spec.name, CLASH_SUFFIX) {
            candidates.push((renamed, MergeAction::Renamed));
        }
        let mut chosen = None;
        for (name, action) in candidates {
            match next.servers.iter().find(|known| known.name == name) {
                Some(known) => {
                    if known.transport != spec.transport
                        || known.enabled != spec.enabled
                        || known.named_profiles_only != project_only
                    {
                        continue;
                    }
                    let mut same = true;
                    for (key, expected) in &planned.secrets {
                        let stored = store.get(&name, key).map_err(|_| {
                            Error::Edit(format!("cannot check credential {key} of server {name}"))
                        })?;
                        if !stored.is_some_and(|value| value.expose() == expected.expose()) {
                            same = false;
                            break;
                        }
                    }
                    if same {
                        chosen = Some((name, MergeAction::Present));
                        break;
                    }
                }
                None => {
                    chosen = Some((name, action));
                    break;
                }
            }
        }
        let Some((name, action)) = chosen else {
            merge.not_imported.push(NotImported {
                name: planned.source_name.clone(),
                origin: planned.origin.clone(),
                reason: format!(
                    "Navak already has other servers named {} and {}{CLASH_SUFFIX}",
                    spec.name, spec.name
                ),
            });
            placed.push((planned.user, planned.projects, None));
            continue;
        };
        let secret_names = planned.secrets.iter().map(|(n, _)| n.clone()).collect();
        merge.servers.push(MergedServer {
            name: name.clone(),
            source_name: planned.source_name.clone(),
            origin: planned.origin.clone(),
            transport: match spec.transport {
                Transport::Stdio { .. } => "stdio",
                Transport::Http { .. } => "http",
            },
            profiles: Vec::new(),
            action,
            secrets: secret_names,
        });
        if action != MergeAction::Present {
            let mut added = planned.spec;
            added.name = name.clone();
            added.named_profiles_only = project_only;
            next.servers.push(added);
            for (secret, value) in planned.secrets {
                merge.secrets.push((name.clone(), secret, value));
            }
        }
        placed.push((planned.user, planned.projects, Some(name)));
    }

    let user: Vec<ServerName> = placed
        .iter()
        .filter(|(user, _, _)| *user)
        .filter_map(|(_, _, name)| name.clone())
        .collect();
    let mut profiles: BTreeMap<String, Vec<ServerName>> = BTreeMap::new();
    for (_, projects, name) in &placed {
        let Some(name) = name else { continue };
        for project in projects {
            profiles
                .entry(project.clone())
                .or_default()
                .push(name.clone());
        }
    }
    let mut membership: BTreeMap<ServerName, Vec<String>> = BTreeMap::new();
    if default_profile == ALL_PROFILE {
        for name in &user {
            membership
                .entry(name.clone())
                .or_default()
                .push(ALL_PROFILE.into());
        }
    } else if next
        .profiles
        .iter()
        .any(|known| known.name == default_profile)
    {
        grow_profile(&mut next, default_profile, &user, &mut merge.profiles);
        for name in &user {
            membership
                .entry(name.clone())
                .or_default()
                .push(default_profile.into());
        }
    }
    for (project, own) in profiles {
        let mut members = user.clone();
        for name in own {
            if !members.contains(&name) {
                members.push(name);
            }
        }
        let base = project_profile(&project);
        let mut profile = base.clone();
        let mut suffix = 2;
        while next.profiles.iter().any(|existing| {
            existing.name == profile
                && (existing.servers.len() != members.len()
                    || !members.iter().all(|name| existing.servers.contains(name)))
        }) {
            profile = format!("{base}-{suffix}");
            suffix += 1;
        }
        grow_profile(&mut next, &profile, &members, &mut merge.profiles);
        for name in members {
            let entry = membership.entry(name).or_default();
            if !entry.contains(&profile) {
                entry.push(profile.clone());
            }
        }
    }
    for server in &mut merge.servers {
        server.profiles = membership.get(&server.name).cloned().unwrap_or_default();
    }
    merge.not_imported.splice(0..0, plan.not_imported);
    next.validate()?;
    *config = next;
    Ok(merge)
}

fn project_profile(project: &str) -> String {
    use sha2::{Digest as _, Sha256};
    let slug = project_slug(project).unwrap_or_else(|| "project".into());
    let normalized = project
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase();
    let hash = format!("{:x}", Sha256::digest(normalized.as_bytes()));
    format!(
        "{PROJECT_PROFILE_PREFIX}{}-{}",
        &slug[..slug.len().min(33)],
        &hash[..16]
    )
}

/// Adds the missing `members` to `profile`, creating it; notes a change in `changed`.
fn grow_profile(
    config: &mut McpConfig,
    profile: &str,
    members: &[ServerName],
    changed: &mut Vec<String>,
) {
    let index = match config
        .profiles
        .iter()
        .position(|known| known.name == profile)
    {
        Some(index) => index,
        None => {
            config.profiles.push(Profile {
                name: profile.to_owned(),
                servers: Vec::new(),
            });
            config.profiles.len() - 1
        }
    };
    let known = &mut config.profiles[index];
    let mut grew = false;
    for name in members {
        if !known.servers.contains(name) {
            known.servers.push(name.clone());
            grew = true;
        }
    }
    if grew && !changed.iter().any(|seen| seen == profile) {
        changed.push(profile.to_owned());
    }
}

#[cfg(test)]
#[path = "claude_tests.rs"]
mod tests;
