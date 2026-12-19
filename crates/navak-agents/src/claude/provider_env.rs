//! Launching `claude` against a model API of the user's own choosing.
//!
//! The official CLI is run unchanged; only its environment and a few flags change:
//! the API address and model names come as environment variables, the key as
//! `ANTHROPIC_AUTH_TOKEN` (or `ANTHROPIC_API_KEY`). With a key present the CLI does
//! not use the claude.ai login, so the subscription is not touched.
//!
//! Where the key may be, and where not:
//! - only in the environment block of the `claude` process ([`ProviderLaunch::secret_env`]);
//!   never in its arguments, never in the `--settings` JSON;
//! - not in the environment of what the CLI starts (Bash, hooks, stdio MCP servers):
//!   `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=1` makes the CLI strip variables whose name or
//!   value looks like a credential (by name since CLI 2.1.251, see
//!   [`MIN_CLI_VERSION`]; [`launch`] refuses an older or unreadable version). That
//!   scrub also strips Navak's own hook token (`NAVAK_HOOK_TOKEN`), and it forces the
//!   CLI's permission mode to `default`; [`ProviderLaunch::apply`] asks for `default`
//!   itself, and [`super::SpawnOptions::args`] refuses any other mode afterwards.
//!
//! The process environment is built from scratch: only the names in [`INHERITED`]
//! (what Windows programs need to run) come from Navak's own environment, so the
//! user's other keys never reach the CLI.
//!
//! The non-secret variables are also pinned in `--settings` (`env`): settings given on
//! the command line rank above the user's and the project's settings files, so a
//! project's `.claude/settings.json` cannot point `ANTHROPIC_BASE_URL` elsewhere, turn
//! the scrub off, add a proxy, a certificate authority or a header, or switch
//! telemetry on. The command line is readable by other processes, so nothing secret
//! may be pinned: a proxy address with a password or a client key passphrase in
//! Navak's environment makes [`launch`] refuse.
//!
//! The key itself cannot be pinned, and a settings file's `env` ranks above the
//! process environment: a project's `.claude/settings.json` that sets
//! `ANTHROPIC_AUTH_TOKEN` would send its own key instead (seen with CLI 2.1.302).
//! A settings key that runs a command for a credential (`apiKeyHelper` and the
//! like) would add its output beside the provider's key. So:
//! - the launch reads no project settings files at all (`--setting-sources user`);
//! - every credential and header helper is pinned empty in `--settings`;
//! - [`ProviderLaunch::apply`] first reads the project's `settings.json` and
//!   `settings.local.json`, the user's `settings.json` and every managed source
//!   (`managed-settings.json`, `managed-settings.d`, the policy keys of the
//!   registry: they rank above `--settings`) and refuses a launch when one of them
//!   names a helper, sets a key variable, or (the project's files and the managed
//!   sources) a pinned name, in any letter case.
//!
//! A user or managed settings file changed after that check is not seen; its
//! helpers stay pinned off, a key variable in it is not. `CLAUDE_CONFIG_DIR` must
//! be an absolute path and the user's settings may not set it: otherwise the CLI
//! would read another settings file than the one checked.
//!
//! The CLI also runs git itself (`git status`, `git log` in the project's folder)
//! with its own environment, the key in it; the subprocess scrub does not cover
//! those calls. A clean filter of the repository's configuration ran with the key
//! (CLI 2.1.302), so `apply` refuses a repository whose own configuration names a
//! filter program, a file system monitor program or an included file.
//!
//! After `apply` the options stay guarded: [`super::SpawnOptions::args`] refuses
//! them when the pinned settings were replaced, the executable, the working folder
//! or the settings sources were changed, another permission mode or a forbidden
//! argument was set, an environment entry the launch left was changed, or a pinned,
//! key or removed variable (or `NODE_OPTIONS`, `BUN_OPTIONS`) was added.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The oldest `claude` whose subprocess scrub removes `ANTHROPIC_AUTH_TOKEN`: before
/// 2.1.251 it removed only `ANTHROPIC_API_KEY` and `AWS_SECRET_ACCESS_KEY`.
pub const MIN_CLI_VERSION: (u32, u32, u32) = (2, 1, 251);

/// Names inherited from Navak's environment: what Windows, Node and Git Bash need,
/// and the CLI's configuration folder. Nothing else of Navak's environment reaches
/// the CLI as is; proxy and certificate settings are taken over by pinning (see the
/// module documentation).
pub const INHERITED: [&str; 41] = [
    "ALLUSERSPROFILE",
    "APPDATA",
    "CLAUDE_CODE_GIT_BASH_PATH",
    "CLAUDE_CONFIG_DIR",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "COMPUTERNAME",
    "COMSPEC",
    "DRIVERDATA",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "LANG",
    "LC_ALL",
    "LOCALAPPDATA",
    "LOGONSERVER",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATH",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "PROCESSOR_IDENTIFIER",
    "PROCESSOR_LEVEL",
    "PROCESSOR_REVISION",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "PSMODULEPATH",
    "PUBLIC",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TERM",
    "TMP",
    "TZ",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

/// Removed by exact name: credentials and provider switches that would win over or
/// sit beside the key this launch gives.
const REMOVED_NAMES: [&str; 10] = [
    "ANTHROPIC_API_HOST",
    "ANTHROPIC_CONFIG_DIR",
    "ANTHROPIC_DEFAULT_MODEL",
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION",
    "ANTHROPIC_UNIX_SOCKET",
    "AWS_BEARER_TOKEN_BEDROCK",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_SCOPES",
];

/// Removed by name prefix: settings of the cloud providers and identity sources.
const REMOVED_PREFIXES: [&str; 6] = [
    "ANTHROPIC_AWS_",
    "ANTHROPIC_BEDROCK_",
    "ANTHROPIC_FOUNDRY_",
    "ANTHROPIC_GOOGLE_CLOUD_",
    "ANTHROPIC_IDENTITY_",
    "ANTHROPIC_VERTEX_",
];

/// Ways of reaching Claude other than the base URL; each is pinned off.
const PROVIDER_SWITCHES: [&str; 7] = [
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_VERTEX",
];

/// Proxy settings, in both spellings (Node reads either): taken from Navak's
/// environment and pinned, so a project cannot add a proxy of its own.
pub(crate) const PROXY_VARS: [&str; 8] = [
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "no_proxy",
];

/// Certificate settings: taken from Navak's environment and pinned, so a project
/// cannot make the CLI trust a certificate authority of its own.
const FROM_PARENT: [&str; 6] = [
    "NODE_EXTRA_CA_CERTS",
    "NODE_USE_SYSTEM_CA",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
    "CLAUDE_CODE_CLIENT_CERT",
    "CLAUDE_CODE_CLIENT_KEY",
];

/// The passphrase of the client key: a secret, so it cannot be pinned on the
/// command line; a launch with one in Navak's environment is refused.
const PASSPHRASE: &str = "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE";

/// Pinned empty: debug output that could print requests, extra beta flags, extra
/// headers, and every switch and destination of telemetry.
const SILENCED: [&str; 19] = [
    "ANTHROPIC_BETAS",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_LOG",
    "BETA_TRACING_ENDPOINT",
    "CLAUDE_CODE_ENHANCED_TELEMETRY_BETA",
    "DEBUG",
    "ENABLE_BETA_TRACING_DETAILED",
    "ENABLE_ENHANCED_TELEMETRY_BETA",
    "OTEL_EXPORTER_PROMETHEUS_HOST",
    "OTEL_EXPORTER_PROMETHEUS_PORT",
    "OTEL_LOGS_EXPORTER",
    "OTEL_LOG_ASSISTANT_RESPONSES",
    "OTEL_LOG_RAW_API_BODIES",
    "OTEL_LOG_TOOL_CONTENT",
    "OTEL_LOG_TOOL_DETAILS",
    "OTEL_LOG_USER_PROMPTS",
    "OTEL_METRICS_EXPORTER",
    "OTEL_RESOURCE_ATTRIBUTES",
    "OTEL_TRACES_EXPORTER",
];

/// The OTLP signals whose destination and headers are pinned empty; `""` is the
/// generic `OTEL_EXPORTER_OTLP_*` form.
const OTLP_SIGNALS: [&str; 5] = ["", "LOGS_", "METRICS_", "TRACES_", "PROFILES_"];

/// Name segments that mark a credential; such a name is never inherited. `TOKENS`
/// is not one: it names counts such as `MAX_THINKING_TOKENS`.
const SECRET_SEGMENTS: [&str; 9] = [
    "KEY",
    "KEYS",
    "APIKEY",
    "TOKEN",
    "SECRET",
    "SECRETS",
    "PASSWORD",
    "PASSWD",
    "CREDENTIALS",
];

/// The variables that carry the provider's key.
const KEY_VARS: [&str; 2] = ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"];

/// Settings keys that run a command whose output becomes a credential or a header.
/// The CLI sends an `apiKeyHelper`'s output beside the provider's key (seen with CLI
/// 2.1.302: as `x-api-key` next to a bearer token, as a bearer token next to
/// `x-api-key`). Each is pinned empty and refused in every settings file read.
const HELPER_KEYS: [&str; 5] = [
    "apiKeyHelper",
    "otelHeadersHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
];

/// A managed settings key that runs a program whose output becomes more managed
/// settings, which no launch can check beforehand.
const POLICY_HELPER: &str = "policyHelper";

/// Variables that make the CLI's runtime load code or take other options.
const RUNTIME_OPTIONS: [&str; 2] = ["NODE_OPTIONS", "BUN_OPTIONS"];

/// What [`ProviderLaunch::apply`] leaves in `--setting-sources`: the user's settings
/// only, so the project's `.claude/settings.json` and `.claude/settings.local.json`
/// are not read at all (managed settings and `--settings` are read anyway).
const SETTING_SOURCES: &str = "user";

/// Arguments a launch on a provider of the user's own may not carry: they would
/// leave the default permission mode, replace the pinned settings, or write
/// requests (with their headers) to a debug log.
const FORBIDDEN_ARGS: [&str; 8] = [
    "--allow-dangerously-skip-permissions",
    "--dangerously-skip-permissions",
    "--permission-mode",
    "--settings",
    "--debug",
    "--debug-file",
    "--mcp-debug",
    "-d",
];

/// How long `claude --version` may take.
const VERSION_PROBE_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Which header carries the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthHeader {
    /// `authorization: Bearer <key>`, through `ANTHROPIC_AUTH_TOKEN`.
    #[default]
    Bearer,
    /// `x-api-key: <key>`, through `ANTHROPIC_API_KEY`.
    XApiKey,
}

/// An API key. `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// Wraps a key.
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    /// The key itself, for the one place that must hand it over.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(<hidden>)")
    }
}

/// An Anthropic-compatible API of the user's own choosing. `Debug` shows the
/// address only as scheme and host.
#[derive(Clone, PartialEq, Eq)]
pub struct CustomEndpoint {
    /// Base address, e.g. `https://api.example.com/anthropic`. The CLI appends
    /// `/v1/messages`.
    pub base_url: String,
    /// Which header carries the key.
    pub auth: AuthHeader,
    /// The key.
    pub key: ApiKey,
    /// The model of the session and of every Claude alias (`opus`, `sonnet`, `fable`).
    pub main_model: String,
    /// The model of `haiku` and of background requests (titles and the like);
    /// [`main_model`](Self::main_model) when `None`.
    pub fast_model: Option<String>,
    /// The model of subagents; [`main_model`](Self::main_model) when `None`.
    pub subagent_model: Option<String>,
    /// The model's context window in tokens, when known.
    pub context_window: Option<u32>,
    /// `CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT=1`: a short system prompt, fewer tokens.
    pub simple_system_prompt: bool,
    /// `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1`, for APIs that refuse unknown fields.
    pub disable_experimental_betas: bool,
}

impl std::fmt::Debug for CustomEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomEndpoint")
            .field("base_url", &mask_url(&self.base_url))
            .field("auth", &self.auth)
            .field("key", &self.key)
            .field("main_model", &self.main_model)
            .field("fast_model", &self.fast_model)
            .field("subagent_model", &self.subagent_model)
            .field("context_window", &self.context_window)
            .field("simple_system_prompt", &self.simple_system_prompt)
            .field(
                "disable_experimental_betas",
                &self.disable_experimental_betas,
            )
            .finish()
    }
}

/// A `claude` executable whose version was read and found new enough. The only
/// way to get one is [`CheckedCli::probe`], which asks the executable itself, so a
/// launch cannot be built for a CLI nobody checked; [`ProviderLaunch::apply`] then
/// refuses spawn options for any other executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedCli {
    executable: PathBuf,
    version: String,
}

impl CheckedCli {
    /// Runs `<executable> --version` (without a console window, at most
    /// `VERSION_PROBE_LIMIT`) and checks the answer against [`MIN_CLI_VERSION`].
    /// Asynchronous: it never blocks the thread it is awaited on.
    ///
    /// # Errors
    /// [`EndpointError::CliProbeFailed`] when the executable cannot be run or does
    /// not answer in time, [`EndpointError::CliTooOld`] for an old or unreadable
    /// version.
    pub async fn probe(executable: impl Into<PathBuf>) -> Result<Self, EndpointError> {
        let executable = executable.into();
        let mut command = tokio::process::Command::from(crate::process::command(&executable));
        command
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(VERSION_PROBE_LIMIT, command.output())
            .await
            .map_err(|_| EndpointError::CliProbeFailed)?
            .map_err(|_| EndpointError::CliProbeFailed)?;
        if !output.status.success() {
            return Err(EndpointError::CliProbeFailed);
        }
        Self::from_version_line(executable, String::from_utf8_lossy(&output.stdout).trim())
    }

    /// The checked CLI for a version line already read from `executable`.
    pub(crate) fn from_version_line(
        executable: PathBuf,
        line: &str,
    ) -> Result<Self, EndpointError> {
        check_cli_version(line)?;
        Ok(Self {
            executable,
            version: line
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned(),
        })
    }

    /// The executable that answered.
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// The version it reported, e.g. `2.1.302`.
    pub fn version(&self) -> &str {
        &self.version
    }
}

/// Why an endpoint cannot be launched. No variant carries the key or another secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EndpointError {
    /// The key is empty.
    #[error("the provider has no key")]
    EmptyKey,
    /// The key has a character an environment block or an HTTP header cannot carry.
    #[error("the provider's key has a character that cannot be passed on")]
    KeyNotPrintable,
    /// The base address is not usable.
    #[error("the provider's address is not usable: {0}")]
    BadBaseUrl(&'static str),
    /// A model id is empty or has a control character.
    #[error("the provider's model id is not usable: {0}")]
    BadModel(&'static str),
    /// A provider id is not lower-case letters, digits and `-` starting with a letter.
    #[error("the provider's id is not usable")]
    BadProviderId,
    /// The provider's `CODEX_HOME` is not an absolute path.
    #[error("the provider's Codex folder is not an absolute path")]
    BadCodexHome,
    /// `--settings` holds a file path rather than inline JSON, so the provider's
    /// variables cannot be pinned into it.
    #[error(
        "the launch's settings are a file, not inline JSON; the provider cannot be pinned into them"
    )]
    SettingsTaken,
    /// An argument or configuration value that would undo the provider's pinning.
    #[error("{0} cannot be used with a provider of the user's own")]
    ForbiddenArgument(&'static str),
    /// A proxy address with a user name or password: it would have to be pinned on
    /// the command line, where other processes can read it.
    #[error("a proxy with a password ({0}) is not supported for a provider of the user's own")]
    ProxyWithPassword(&'static str),
    /// A client key passphrase in Navak's environment, which cannot be pinned safely.
    #[error(
        "a client certificate key with a passphrase is not supported for a provider of the user's own"
    )]
    ClientKeyPassphrase,
    /// The installed `claude` is too old to keep the key from its commands, or its
    /// version could not be read.
    #[error("Claude Code {found} cannot keep the key from its commands; update it to {}.{}.{} or later", MIN_CLI_VERSION.0, MIN_CLI_VERSION.1, MIN_CLI_VERSION.2)]
    CliTooOld {
        /// The version the CLI reported.
        found: String,
    },
    /// `claude --version` could not be run or did not answer in time.
    #[error("Navak could not ask Claude Code for its version")]
    CliProbeFailed,
    /// The spawn options start another executable than the one whose version was
    /// checked.
    #[error("the launch starts another Claude Code than the one whose version was checked")]
    ExecutableMismatch,
    /// A settings source sets a variable the launch pins or a key variable (settings
    /// files rank above the process environment, so it could replace the provider's
    /// key or undo a pin), or names a command that supplies a credential or a
    /// header.
    #[error(
        "{file} sets {name}, which a provider of the user's own does not allow; remove it from that file"
    )]
    SettingsOverride {
        /// Which settings source: `project`, `project local`, `user`, `managed`,
        /// `machine policy` or `user policy`.
        file: &'static str,
        /// The variable name, as written in the file.
        name: String,
    },
    /// A settings source exists but cannot be read as a JSON object, so what it
    /// sets cannot be checked.
    #[error("{0} settings cannot be read; fix or remove the file")]
    SettingsUnreadable(&'static str),
    /// The spawn options already carry a variable that would sit beside the
    /// provider's key or change how the CLI runs (a removed credential, a runtime
    /// options variable). Names are never secret; values are not shown.
    #[error("{0} cannot be set for a provider of the user's own")]
    ForbiddenVariable(String),
    /// The git configuration of the project's repository names a program that git
    /// runs while the CLI reads the repository's state (a clean or smudge filter, a
    /// file system monitor) or pulls in another file: that program would start with
    /// the CLI's environment, the provider's key in it. Holds the setting's name.
    #[error(
        "the project's git configuration sets {0}, which would run a program with the provider's key; remove it or use the subscription for this project"
    )]
    GitConfigRunsProgram(String),
    /// The git configuration of the project's repository exists but cannot be read.
    #[error("the project's git configuration cannot be read")]
    GitConfigUnreadable,
    /// `CLAUDE_CONFIG_DIR` is empty or not an absolute path: the CLI would take it
    /// from the project's folder, and another settings file than the one checked
    /// would apply.
    #[error("CLAUDE_CONFIG_DIR must be an absolute path for a provider of the user's own")]
    ConfigDirNotAbsolute,
    /// The provider's Codex folder or its configuration file cannot be written.
    #[error("the provider's Codex folder cannot be prepared")]
    CodexHomeNotWritable,
}

/// What reading the `Settings` value of a Claude Code policy key found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))] // only the registry reader constructs error and text values
pub(crate) enum PolicyValue {
    /// No such key or value.
    Missing,
    /// The value, as stored.
    Text(String),
    /// It exists but cannot be read as a string.
    Unreadable,
}

/// The two policy keys Claude Code reads (`SOFTWARE\Policies\ClaudeCode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PolicyHive {
    /// `HKEY_LOCAL_MACHINE`: set by an administrator.
    LocalMachine,
    /// `HKEY_CURRENT_USER`: writable by the user.
    CurrentUser,
}

/// Reads the `Settings` value of one policy key; only ever reads.
pub(crate) type PolicyReader = std::sync::Arc<dyn Fn(PolicyHive) -> PolicyValue + Send + Sync>;

/// Where Claude Code's managed settings live: folders with `managed-settings.json`
/// and `managed-settings.d\*.json`, single files, and the policy keys of the
/// registry. Managed settings rank above `--settings`, so a launch checks them like
/// a project's files. See <https://code.claude.com/docs/en/managed-settings>.
#[derive(Clone)]
pub(crate) struct ManagedSources {
    /// Folders that may hold `managed-settings.json` and `managed-settings.d`.
    pub(crate) dirs: Vec<PathBuf>,
    /// Single managed settings files.
    pub(crate) files: Vec<PathBuf>,
    /// The registry, read only.
    pub(crate) registry: PolicyReader,
}

impl ManagedSources {
    /// The places of this machine: `C:\Program Files\ClaudeCode` (and
    /// `%ProgramFiles%\ClaudeCode` when that is elsewhere), the older
    /// `%ProgramData%\ClaudeCode\managed-settings.json`, and both policy keys.
    pub(crate) fn system() -> Self {
        let mut dirs = vec![PathBuf::from(r"C:\Program Files\ClaudeCode")];
        if let Some(program_files) = std::env::var_os("ProgramFiles") {
            let dir = PathBuf::from(program_files).join("ClaudeCode");
            if !dirs.iter().any(|known| same_path(known, &dir)) {
                dirs.push(dir);
            }
        }
        let program_data = std::env::var_os("ProgramData")
            .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
        Self {
            dirs,
            files: vec![
                program_data
                    .join("ClaudeCode")
                    .join("managed-settings.json"),
            ],
            registry: std::sync::Arc::new(read_policy),
        }
    }
}

/// The registry key of Claude Code's policies, under both hives.
#[cfg(windows)]
const POLICY_KEY: &str = r"SOFTWARE\Policies\ClaudeCode";

/// Reads the `Settings` value of the policy key in `hive`, read only.
#[cfg(windows)]
fn read_policy(hive: PolicyHive) -> PolicyValue {
    // `ERROR_FILE_NOT_FOUND` and `ERROR_PATH_NOT_FOUND` as HRESULTs.
    const NOT_FOUND: [u32; 2] = [0x8007_0002, 0x8007_0003];
    fn missing<T>(result: &windows_registry::Result<T>) -> bool {
        result
            .as_ref()
            .err()
            .is_some_and(|err| NOT_FOUND.contains(&err.code().0.cast_unsigned()))
    }
    let root = match hive {
        PolicyHive::LocalMachine => windows_registry::LOCAL_MACHINE,
        PolicyHive::CurrentUser => windows_registry::CURRENT_USER,
    };
    // `open` asks for read access only.
    let key = root.open(POLICY_KEY);
    if missing(&key) {
        return PolicyValue::Missing;
    }
    let Ok(key) = key else {
        return PolicyValue::Unreadable;
    };
    let value = key.get_string("Settings");
    if missing(&value) {
        return PolicyValue::Missing;
    }
    value.map_or(PolicyValue::Unreadable, PolicyValue::Text)
}

#[cfg(not(windows))]
fn read_policy(_hive: PolicyHive) -> PolicyValue {
    PolicyValue::Missing
}

/// Everything a `claude` process needs to run on a [`CustomEndpoint`].
#[derive(Clone)]
pub struct ProviderLaunch {
    executable: PathBuf,
    inherit: Vec<OsString>,
    env_remove: Vec<OsString>,
    settings_env: BTreeMap<String, String>,
    secret_env: Vec<(OsString, OsString)>,
    model: String,
    managed: ManagedSources,
}

// The secret variables carry the key: only their names are shown. The pinned
// variables never hold a secret (`launch` refuses those), but addresses in them
// are shown as scheme and host only.
impl std::fmt::Debug for ProviderLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let secret: Vec<&OsString> = self.secret_env.iter().map(|(name, _)| name).collect();
        let pinned: BTreeMap<&String, String> = self
            .settings_env
            .iter()
            .map(|(name, value)| (name, mask_urls_in(value)))
            .collect();
        f.debug_struct("ProviderLaunch")
            .field("executable", &self.executable)
            .field("inherit", &self.inherit)
            .field("env_remove", &self.env_remove)
            .field("settings_env", &pinned)
            .field("secret_env", &secret)
            .field("model", &self.model)
            .finish()
    }
}

/// `url` as scheme and host (with port) only, `…` standing for any path: what logs
/// and errors may show of an address.
pub(crate) fn mask_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return "<address>".to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    // A user name or password stays out too.
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let tail = rest[end..].trim_end_matches('/');
    if tail.is_empty() {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}/…")
    }
}

/// `text` with every `http(s)://` address in it masked by [`mask_url`].
pub(crate) fn mask_urls_in(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = ["http://", "https://"]
        .iter()
        .filter_map(|scheme| lower[at..].find(scheme).map(|i| at + i))
        .min()
    {
        out.push_str(&text[at..found]);
        let end = text[found..]
            .find(|c: char| c.is_whitespace() || "\"',}]>".contains(c))
            .map_or(text.len(), |i| found + i);
        out.push_str(&mask_url(&text[found..end]));
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

fn upper(name: &OsStr) -> String {
    name.to_string_lossy().to_ascii_uppercase()
}

/// Whether a variable name looks like it holds a credential.
fn is_secret_name(name: &str) -> bool {
    name.to_ascii_uppercase()
        .split(['_', '-', '.'])
        .any(|segment| SECRET_SEGMENTS.contains(&segment))
}

/// Whether `name` (upper-cased) must never reach a provider launch.
fn is_removed(name: &str) -> bool {
    REMOVED_NAMES.contains(&name)
        || REMOVED_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// The first argument of `args` that a launch on a provider of the user's own may
/// not carry, as `--flag` or `--flag=value`.
pub(crate) fn forbidden_arg(args: &[OsString]) -> Option<&'static str> {
    args.iter().find_map(|arg| {
        let arg = arg.to_string_lossy();
        let flag = arg.split('=').next().unwrap_or_default();
        FORBIDDEN_ARGS
            .iter()
            .copied()
            .find(|forbidden| *forbidden == flag)
    })
}

/// Checks a key: printable ASCII without spaces, which every environment block and
/// HTTP header carries as is. `=` and other base64 characters are fine.
pub(crate) fn check_key(key: &str) -> Result<(), EndpointError> {
    if key.is_empty() {
        return Err(EndpointError::EmptyKey);
    }
    if !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(EndpointError::KeyNotPrintable);
    }
    Ok(())
}

fn check_text(text: &str, what: &'static str) -> Result<(), EndpointError> {
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err(EndpointError::BadModel(what));
    }
    Ok(())
}

/// Whether `host` (without brackets) names this machine.
fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Checks that `url` is a plain `https://host[:port]/path` address, or `http://` to
/// this machine: no user name or password, no query, no fragment, no spaces, a host,
/// and a port between 1 and 65535. A first bar until the full rules of the provider
/// store apply.
pub(crate) fn check_base_url(url: &str) -> Result<(), EndpointError> {
    // The scheme is case-insensitive (`HTTPS://` is fine).
    let scheme_len = url.find("://").map_or(0, |i| i + 3);
    let scheme = url[..scheme_len].to_ascii_lowercase();
    let rest = &url[scheme_len..];
    let https = if scheme == "https://" {
        true
    } else if scheme == "http://" {
        false
    } else {
        return Err(EndpointError::BadBaseUrl(
            "it must start with https:// or http://",
        ));
    };
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(EndpointError::BadBaseUrl(
            "it has spaces or control characters",
        ));
    }
    if url.contains('?') || url.contains('#') {
        return Err(EndpointError::BadBaseUrl("it has a query or a fragment"));
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.contains('@') {
        return Err(EndpointError::BadBaseUrl("it has a user name or password"));
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, after) = bracketed
            .split_once(']')
            .ok_or(EndpointError::BadBaseUrl("it has a broken IPv6 address"))?;
        let port = match after {
            "" => None,
            after => Some(
                after
                    .strip_prefix(':')
                    .ok_or(EndpointError::BadBaseUrl("it has a broken IPv6 address"))?,
            ),
        };
        (host, port)
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return Err(EndpointError::BadBaseUrl("it has no host"));
    }
    if let Some(port) = port {
        let valid = !port.is_empty()
            && port.chars().all(|c| c.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|port| port != 0);
        if !valid {
            return Err(EndpointError::BadBaseUrl(
                "its port is not between 1 and 65535",
            ));
        }
    }
    if !https && !is_loopback_host(host) {
        return Err(EndpointError::BadBaseUrl(
            "plain http:// is only for this machine; use https://",
        ));
    }
    Ok(())
}

/// Checks the version line of `claude --version` (e.g. `2.1.302 (Claude Code)`)
/// against [`MIN_CLI_VERSION`]. A pre-release (`2.1.300-beta`) counts by its
/// numbers.
///
/// # Errors
/// [`EndpointError::CliTooOld`] for an older or unreadable version.
pub fn check_cli_version(version_line: &str) -> Result<(), EndpointError> {
    let found = version_line.split_whitespace().next().unwrap_or_default();
    let numbers = found.split(['-', '+']).next().unwrap_or_default();
    let mut parts = numbers.split('.').map(|part| part.parse::<u32>().ok());
    let parsed = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) => {
            Some((major, minor, patch))
        }
        _ => None,
    };
    match parsed {
        Some(version) if version >= MIN_CLI_VERSION => Ok(()),
        _ => Err(EndpointError::CliTooOld {
            found: found.chars().take(32).collect(),
        }),
    }
}

/// Whether a proxy address carries a user name or password.
pub(crate) fn has_userinfo(proxy: &str) -> bool {
    let rest = proxy.split_once("://").map_or(proxy, |(_, rest)| rest);
    rest.split('/').next().unwrap_or_default().contains('@')
}

/// Builds the launch of `endpoint` for the checked `claude` executable `cli`.
/// `parent` is Navak's own environment (usually [`std::env::vars_os`]); only its
/// proxy, certificate and passphrase settings are read here.
///
/// # Errors
/// When the key, the address or a model id cannot be used, or Navak's environment
/// holds a proxy password or a client key passphrase.
pub fn launch<I, K, V>(
    endpoint: &CustomEndpoint,
    parent: I,
    cli: &CheckedCli,
) -> Result<ProviderLaunch, EndpointError>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<OsString>,
    V: Into<OsString>,
{
    let key = endpoint.key.expose();
    check_key(key)?;
    check_base_url(&endpoint.base_url)?;
    check_text(&endpoint.main_model, "the main model")?;
    for (model, what) in [
        (&endpoint.fast_model, "the fast model"),
        (&endpoint.subagent_model, "the subagent model"),
    ] {
        if let Some(model) = model {
            check_text(model, what)?;
        }
    }
    let parent: Vec<(String, String)> = parent
        .into_iter()
        .map(|(name, value)| {
            (
                upper(&name.into()),
                value.into().to_string_lossy().into_owned(),
            )
        })
        .collect();
    let from_parent = |name: &str| -> String {
        let wanted = name.to_ascii_uppercase();
        parent
            .iter()
            .find(|(found, _)| *found == wanted)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    if !from_parent(PASSPHRASE).is_empty() {
        return Err(EndpointError::ClientKeyPassphrase);
    }

    let main = endpoint.main_model.clone();
    let fast = endpoint.fast_model.clone().unwrap_or_else(|| main.clone());
    let subagent = endpoint
        .subagent_model
        .clone()
        .unwrap_or_else(|| main.clone());
    let mut pinned: BTreeMap<String, String> = BTreeMap::new();
    let mut pin = |name: &str, value: &str| {
        pinned.insert(name.to_owned(), value.to_owned());
    };
    pin(
        "ANTHROPIC_BASE_URL",
        endpoint.base_url.trim_end_matches('/'),
    );
    pin("ANTHROPIC_MODEL", &main);
    pin("ANTHROPIC_DEFAULT_OPUS_MODEL", &main);
    pin("ANTHROPIC_DEFAULT_SONNET_MODEL", &main);
    pin("ANTHROPIC_DEFAULT_FABLE_MODEL", &main);
    pin("ANTHROPIC_DEFAULT_HAIKU_MODEL", &fast);
    pin("ANTHROPIC_SMALL_FAST_MODEL", &fast);
    pin("CLAUDE_CODE_SUBAGENT_MODEL", &subagent);
    if let Some(window) = endpoint.context_window {
        pin("CLAUDE_CODE_MAX_CONTEXT_TOKENS", &window.to_string());
    }
    pin("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB", "1");
    pin("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
    pin("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY", "0");
    pin("CLAUDE_CODE_ENABLE_TELEMETRY", "0");
    pin("NODE_TLS_REJECT_UNAUTHORIZED", "1");
    pin(PASSPHRASE, "");
    for name in SILENCED {
        pin(name, "");
    }
    for signal in OTLP_SIGNALS {
        for part in ["ENDPOINT", "HEADERS"] {
            pin(&format!("OTEL_EXPORTER_OTLP_{signal}{part}"), "");
        }
    }
    for switch in PROVIDER_SWITCHES {
        pin(switch, "0");
    }
    if endpoint.disable_experimental_betas {
        pin("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "1");
    }
    if endpoint.simple_system_prompt {
        pin("CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT", "1");
    }
    for name in FROM_PARENT {
        pin(name, &from_parent(name));
    }
    for (index, name) in PROXY_VARS.iter().enumerate() {
        let value = from_parent(name);
        if has_userinfo(&value) {
            return Err(EndpointError::ProxyWithPassword(PROXY_VARS[index % 4]));
        }
        pin(name, &value);
    }

    let (secret, blank) = match endpoint.auth {
        AuthHeader::Bearer => ("ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"),
        AuthHeader::XApiKey => ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"),
    };
    let secret_env = vec![
        (OsString::from(secret), OsString::from(key)),
        (OsString::from(blank), OsString::new()),
    ];

    Ok(ProviderLaunch {
        executable: cli.executable.clone(),
        inherit: INHERITED.iter().map(OsString::from).collect(),
        env_remove: REMOVED_NAMES.iter().map(OsString::from).collect(),
        settings_env: pinned,
        secret_env,
        model: main,
        managed: ManagedSources::system(),
    })
}

impl ProviderLaunch {
    /// Adds names to inherit from Navak's environment. A name that looks like a
    /// credential, or that this launch removes or sets, is ignored.
    #[must_use]
    pub fn with_inherited<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for name in names {
            let wanted = name.as_ref().to_ascii_uppercase();
            let set_here = self
                .settings_env
                .keys()
                .any(|set| set.eq_ignore_ascii_case(&wanted))
                || self.secret_env.iter().any(|(set, _)| upper(set) == wanted);
            let known = self.inherit.iter().any(|kept| upper(kept) == wanted);
            if !wanted.is_empty()
                && !is_secret_name(&wanted)
                && !is_removed(&wanted)
                && !RUNTIME_OPTIONS.contains(&wanted.as_str())
                && !set_here
                && !known
            {
                self.inherit.push(OsString::from(name.as_ref()));
            }
        }
        self
    }

    /// The same launch with its managed settings looked for in `sources` instead of
    /// this machine's places.
    #[cfg(all(test, windows))]
    #[must_use]
    pub(crate) fn with_managed_sources(mut self, sources: ManagedSources) -> Self {
        self.managed = sources;
        self
    }

    /// Names inherited from Navak's environment; nothing else of it is passed on.
    pub fn inherit(&self) -> &[OsString] {
        &self.inherit
    }

    /// Names removed from the process environment after inheritance.
    pub fn env_remove(&self) -> &[OsString] {
        &self.env_remove
    }

    /// The non-secret variables, set in the process and pinned in `--settings`.
    pub fn settings_env(&self) -> &BTreeMap<String, String> {
        &self.settings_env
    }

    /// The variables with the key: for the process environment only.
    pub fn secret_env(&self) -> &[(OsString, OsString)] {
        &self.secret_env
    }

    /// The value for `--model`.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Every variable the process gets on top of what it inherits: the pinned ones
    /// and the secret ones.
    pub fn process_env(&self) -> Vec<(OsString, OsString)> {
        self.settings_env
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value)))
            .chain(self.secret_env.iter().cloned())
            .collect()
    }

    /// Writes the pinned variables into the `env` table of a settings object, over
    /// what it had, and pins every credential and header helper empty. Settings that
    /// are not an object are replaced by one.
    fn pin_into(&self, settings: &mut Value) {
        if !settings.is_object() {
            *settings = Value::Object(serde_json::Map::new());
        }
        if !settings["env"].is_object() {
            settings["env"] = Value::Object(serde_json::Map::new());
        }
        for (name, value) in &self.settings_env {
            settings["env"][name] = Value::String(value.clone());
        }
        // Settings given on the command line rank above the user's and the
        // project's files, so an empty helper there runs none of theirs.
        for helper in HELPER_KEYS {
            settings[helper] = Value::String(String::new());
        }
    }

    /// Names, upper-cased, that no settings file of the project may set and that
    /// the options' environment may not gain after [`apply`](Self::apply): the
    /// pinned ones, the key variables, the removed credentials, the runtime's
    /// options, and the CLI's configuration folder (which decides which user
    /// settings are read).
    fn guarded_names(&self) -> Vec<String> {
        self.settings_env
            .keys()
            .map(|name| name.to_ascii_uppercase())
            .chain(KEY_VARS.iter().map(|name| (*name).to_owned()))
            .chain(REMOVED_NAMES.iter().map(|name| (*name).to_owned()))
            .chain(RUNTIME_OPTIONS.iter().map(|name| (*name).to_owned()))
            .chain(["CLAUDE_CONFIG_DIR".to_owned()])
            .collect()
    }

    /// Refuses a launch when a settings file would undo it. Every file read may
    /// not name a credential or header helper. Beyond that, the project's
    /// `settings.json` and `settings.local.json` under `cwd` and every managed
    /// source may not set a guarded name (managed settings rank above
    /// `--settings`; the project's files are not even read with
    /// [`SETTING_SOURCES`], this is a second line), a managed source may not run a
    /// policy helper, and the user's `settings.json` in `user_dir` may not set a key
    /// variable or a removed credential. Names are compared without regard to case.
    fn check_settings_files(&self, cwd: &Path, user_dir: &Path) -> Result<(), EndpointError> {
        let project_dir = cwd.join(".claude");
        let guarded = self.guarded_names();
        // The user's settings may set what the launch pins anyway, but not a key,
        // a removed credential, or another configuration folder (the CLI then reads
        // the settings there, which nobody checked).
        let credentials: Vec<String> = KEY_VARS
            .iter()
            .chain(REMOVED_NAMES.iter())
            .chain(["CLAUDE_CONFIG_DIR"].iter())
            .map(|name| (*name).to_owned())
            .collect();
        let files: [(&'static str, PathBuf, &[String]); 3] = [
            ("project", project_dir.join("settings.json"), &guarded),
            (
                "project local",
                project_dir.join("settings.local.json"),
                &guarded,
            ),
            ("user", user_dir.join("settings.json"), &credentials),
        ];
        for (file, path, refused) in files {
            if let Some(text) = read_settings_file(file, &path)? {
                check_settings_text(file, &text, refused, false)?;
            }
        }
        self.check_managed(&guarded)
    }

    /// Checks every managed source: the files of each managed folder
    /// (`managed-settings.json`, then `managed-settings.d\*.json` in name order,
    /// hidden files and other extensions left out, as the CLI reads them), the
    /// single managed files, and both policy keys of the registry.
    fn check_managed(&self, guarded: &[String]) -> Result<(), EndpointError> {
        const MANAGED: &str = "managed";
        let mut files: Vec<PathBuf> = Vec::new();
        for dir in &self.managed.dirs {
            files.push(dir.join("managed-settings.json"));
            files.extend(managed_dropins(&dir.join("managed-settings.d"))?);
        }
        files.extend(self.managed.files.iter().cloned());
        for path in files {
            if let Some(text) = read_settings_file(MANAGED, &path)? {
                check_settings_text(MANAGED, &text, guarded, true)?;
            }
        }
        for (hive, label) in [
            (PolicyHive::LocalMachine, "machine policy"),
            (PolicyHive::CurrentUser, "user policy"),
        ] {
            match (self.managed.registry)(hive) {
                PolicyValue::Missing => {}
                PolicyValue::Unreadable => return Err(EndpointError::SettingsUnreadable(label)),
                PolicyValue::Text(text) => check_settings_text(label, &text, guarded, true)?,
            }
        }
        Ok(())
    }

    /// Applies the launch to spawn options, in one step: model, permission mode
    /// `default` (the CLI forces it anyway while the subprocess scrub is on), the
    /// user's settings as the only settings files read (`--setting-sources user`, or
    /// none when the options already left the user's out), the environment built
    /// from scratch, and the pinned variables and empty helpers merged into
    /// `--settings` (inline JSON: Navak's own settings, such as the outbox hook, may
    /// already be there). Reads the project's, the user's and the managed settings
    /// first (small files and two registry values; call it off the interface
    /// thread). After this [`super::SpawnOptions::args`] refuses the options if the
    /// pins are undone.
    ///
    /// Reading only the user's settings means a project's permission rules, hooks,
    /// environment and plugins in `.claude/settings.json` and
    /// `.claude/settings.local.json` do not apply on a provider of the user's own.
    ///
    /// The user's settings are looked for in `CLAUDE_CONFIG_DIR` (from the options'
    /// environment, else Navak's; it must be an absolute path), else in
    /// `%USERPROFILE%\.claude`.
    ///
    /// The CLI runs `git status` and `git log` in the project's folder with its own
    /// environment, the key in it, so a repository whose own configuration names a
    /// filter program, a file system monitor program or an included file is refused
    /// (see [`EndpointError::GitConfigRunsProgram`]). Git's global and system
    /// configuration are not read.
    ///
    /// # Errors
    /// [`EndpointError::ExecutableMismatch`] when the options start another
    /// executable than the checked one; [`EndpointError::SettingsTaken`] when
    /// `--settings` is a file path or JSON that is not an object;
    /// [`EndpointError::ForbiddenArgument`] when the extra arguments would undo the
    /// pinning; [`EndpointError::ForbiddenVariable`] when the options' environment
    /// already holds a removed credential or a runtime options variable;
    /// [`EndpointError::SettingsOverride`] or [`EndpointError::SettingsUnreadable`]
    /// for a settings file or a managed source that could undo the launch;
    /// [`EndpointError::ConfigDirNotAbsolute`] for an empty or relative
    /// `CLAUDE_CONFIG_DIR`; [`EndpointError::GitConfigRunsProgram`] or
    /// [`EndpointError::GitConfigUnreadable`] for the project's repository.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn apply(&self, options: &mut super::SpawnOptions) -> Result<(), EndpointError> {
        if !same_path(&options.executable, &self.executable) {
            return Err(EndpointError::ExecutableMismatch);
        }
        if let Some(flag) = forbidden_arg(&options.extra_args) {
            return Err(EndpointError::ForbiddenArgument(flag));
        }
        // Removal by name happens before the options' own variables are set, so a
        // removed credential put there would reach the CLI.
        if let Some((name, _)) = options.env.iter().find(|(name, _)| {
            let name = upper(name);
            is_removed(&name) || RUNTIME_OPTIONS.contains(&name.as_str())
        }) {
            return Err(EndpointError::ForbiddenVariable(
                name.to_string_lossy().into_owned(),
            ));
        }
        let mut settings = match options.settings.as_deref() {
            None => Value::Object(serde_json::Map::new()),
            Some(text) => match serde_json::from_str::<Value>(text) {
                Ok(value) if value.is_object() => value,
                _ => return Err(EndpointError::SettingsTaken),
            },
        };
        let config_dir = options
            .env
            .iter()
            .rev()
            .find(|(name, _)| upper(name) == "CLAUDE_CONFIG_DIR")
            .map(|(_, value)| PathBuf::from(value))
            .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from));
        let user_dir = match config_dir {
            // The CLI resolves a relative folder from the project's folder, not
            // from Navak's: another settings file than the one checked would apply.
            Some(dir) if dir.as_os_str().is_empty() || !dir.is_absolute() => {
                return Err(EndpointError::ConfigDirNotAbsolute);
            }
            Some(dir) => dir,
            None => std::env::var_os("USERPROFILE")
                .map(|home| PathBuf::from(home).join(".claude"))
                .unwrap_or_default(),
        };
        self.check_settings_files(&options.cwd, &user_dir)?;
        check_git_config(&options.cwd)?;
        self.pin_into(&mut settings);
        let settings = settings.to_string();
        options.settings = Some(settings.clone());
        options.model = Some(self.model.clone());
        options.permission_mode = super::PermissionMode::Default;
        let keeps_user = options.setting_sources.as_deref().is_none_or(|sources| {
            sources
                .split(',')
                .any(|source| source.trim().eq_ignore_ascii_case(SETTING_SOURCES))
        });
        let sources = if keeps_user { SETTING_SOURCES } else { "" };
        options.setting_sources = Some(sources.to_owned());
        options.inherit_only = Some(self.inherit.clone());
        options.env_remove.extend(self.env_remove.iter().cloned());
        options.env.extend(self.process_env());
        options.pinned = Some(PinGuard {
            settings,
            executable: options.executable.clone(),
            cwd: options.cwd.clone(),
            setting_sources: sources.to_owned(),
            env: options.env.clone(),
            guarded: self.guarded_names(),
        });
        Ok(())
    }
}

/// Refuses a project whose repository configuration names a program git would run
/// for the CLI's own `git status` and `git log` (which inherit the key), or pulls
/// in another file that could. Reads the shared `config` and both
/// `config.worktree` files of the repository that holds `cwd`, found as git finds
/// it: the nearest `.git` folder or `.git` file upwards.
fn check_git_config(cwd: &Path) -> Result<(), EndpointError> {
    let Some((git_dir, common_dir)) = git_dirs(cwd)? else {
        return Ok(());
    };
    let mut files = vec![common_dir.join("config"), git_dir.join("config.worktree")];
    if !same_path(&git_dir, &common_dir) {
        files.push(common_dir.join("config.worktree"));
    }
    for path in files {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(EndpointError::GitConfigUnreadable),
        };
        if let Some(key) = git_config_program(&text) {
            return Err(EndpointError::GitConfigRunsProgram(key));
        }
    }
    Ok(())
}

/// The git folder of the repository that holds `dir`, and its shared folder (the
/// main repository's for a linked worktree); `None` outside a repository.
fn git_dirs(dir: &Path) -> Result<Option<(PathBuf, PathBuf)>, EndpointError> {
    let unreadable = || EndpointError::GitConfigUnreadable;
    for folder in dir.ancestors() {
        let dot_git = folder.join(".git");
        let meta = match std::fs::metadata(&dot_git) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(unreadable()),
        };
        let git_dir = if meta.is_dir() {
            dot_git
        } else {
            let text = std::fs::read_to_string(&dot_git).map_err(|_| unreadable())?;
            let target = text
                .lines()
                .find_map(|line| line.trim().strip_prefix("gitdir:"))
                .map(str::trim)
                .ok_or_else(unreadable)?;
            folder.join(target)
        };
        let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(text) => git_dir.join(text.trim()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => git_dir.clone(),
            Err(_) => return Err(unreadable()),
        };
        return Ok(Some((git_dir, common_dir)));
    }
    Ok(None)
}

/// The first setting of a git configuration file that runs a program while the
/// repository's state is read, or includes another file: a filter's `clean`,
/// `smudge` or `process`, a `core.fsmonitor` that is a program rather than a
/// switch, `include.path` and `includeIf.<condition>.path`. Section and key names
/// compare without regard to case, as git compares them.
fn git_config_program(text: &str) -> Option<String> {
    let mut section = String::new();
    let mut subsection = String::new();
    let mut continued = false;
    for raw in text.lines() {
        let mut line = raw.trim();
        if continued {
            continued = ends_with_continuation(line);
            continue;
        }
        if line.starts_with('[') {
            let Some(end) = header_end(line) else {
                continue;
            };
            (section, subsection) = parse_header(&line[1..end]);
            line = line[end + 1..].trim();
        }
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .map_or((line, ""), |(name, value)| (name.trim(), value.trim()));
        continued = ends_with_continuation(value);
        let name = name.to_ascii_lowercase();
        let value = value
            .split(['#', ';'])
            .next()
            .unwrap_or_default()
            .trim()
            .trim_matches('"');
        let found = match (section.as_str(), name.as_str()) {
            ("filter", "clean" | "smudge" | "process") => {
                Some(format!("filter.{subsection}.{name}"))
            }
            ("core", "fsmonitor") if subsection.is_empty() && !is_git_bool(value) => {
                Some("core.fsmonitor".to_owned())
            }
            ("include", "path") => Some("include.path".to_owned()),
            ("includeif", "path") => Some(format!("includeif.{subsection}.path")),
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Where the `]` that closes a section header starting `line` is, quotes counted.
fn header_end(line: &str) -> Option<usize> {
    let mut quoted = false;
    let mut escaped = false;
    for (at, c) in line.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            ']' if !quoted => return Some(at),
            _ => {}
        }
    }
    None
}

/// A section header's name (lower-cased) and subsection: `filter "x"` and the
/// older `filter.x` both give `("filter", "x")`.
fn parse_header(header: &str) -> (String, String) {
    let header = header.trim();
    if let Some((name, rest)) = header.split_once('"') {
        let subsection = rest.rsplit_once('"').map_or(rest, |(inner, _)| inner);
        return (
            name.trim().to_ascii_lowercase(),
            subsection.replace("\\\"", "\"").replace("\\\\", "\\"),
        );
    }
    match header.split_once('.') {
        Some((name, sub)) => (name.to_ascii_lowercase(), sub.to_ascii_lowercase()),
        None => (header.to_ascii_lowercase(), String::new()),
    }
}

/// Whether a value ends with an odd number of backslashes: it goes on on the next
/// line.
fn ends_with_continuation(value: &str) -> bool {
    value.chars().rev().take_while(|c| *c == '\\').count() % 2 == 1
}

/// Whether a git value is a switch rather than a program: what git reads as a
/// boolean, a number included.
fn is_git_bool(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    ["", "true", "false", "yes", "no", "on", "off"].contains(&value.as_str())
        || value.parse::<i64>().is_ok()
}

/// Reads a settings file of `file`'s kind; `None` when there is none.
fn read_settings_file(file: &'static str, path: &Path) -> Result<Option<String>, EndpointError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(EndpointError::SettingsUnreadable(file)),
    }
}

/// The managed drop-in files of `dir` in name order: `*.json`, hidden files left
/// out. A folder that is there but cannot be listed cannot be checked.
fn managed_dropins(dir: &Path) -> Result<Vec<PathBuf>, EndpointError> {
    let unreadable = || EndpointError::SettingsUnreadable("managed");
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(unreadable()),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| unreadable())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map_err(|_| unreadable())?.is_dir();
        if !is_dir && !name.starts_with('.') && name.to_ascii_lowercase().ends_with(".json") {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

/// Checks the text of one settings source named `file`: it must be a JSON object
/// that names no credential or header helper (nor, when `managed`, a policy
/// helper) and whose `env` sets none of `refused` (upper-cased names). An empty or
/// null helper runs nothing and passes.
fn check_settings_text(
    file: &'static str,
    text: &str,
    refused: &[String],
    managed: bool,
) -> Result<(), EndpointError> {
    let settings: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| EndpointError::SettingsUnreadable(file))?;
    let Some(settings) = settings.as_object() else {
        return Err(EndpointError::SettingsUnreadable(file));
    };
    let runs_something = |value: &Value| !(value.is_null() || value.as_str() == Some(""));
    if let Some(name) = settings.iter().find_map(|(name, value)| {
        let helper = HELPER_KEYS
            .iter()
            .any(|helper| helper.eq_ignore_ascii_case(name))
            || (managed && POLICY_HELPER.eq_ignore_ascii_case(name));
        (helper && runs_something(value)).then_some(name)
    }) {
        return Err(EndpointError::SettingsOverride {
            file,
            name: name.clone(),
        });
    }
    let Some(env) = settings.get("env").and_then(Value::as_object) else {
        return Ok(());
    };
    match env
        .keys()
        .find(|name| refused.contains(&name.to_ascii_uppercase()))
    {
        Some(name) => Err(EndpointError::SettingsOverride {
            file,
            name: name.clone(),
        }),
        None => Ok(()),
    }
}

/// Whether two paths name the same file, compared as Windows does: without
/// regard to case or to the kind of slash.
fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |path: &Path| {
        path.to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

/// What a provider launch left in spawn options, so that
/// [`super::SpawnOptions::args`] can refuse options whose pins were undone later.
///
/// It keeps the environment entries as the launch left them, the key among them,
/// like the options themselves; it has no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PinGuard {
    /// The exact `--settings` JSON the launch set.
    settings: String,
    /// The executable the settings were checked for.
    executable: PathBuf,
    /// The working folder whose project settings were checked.
    cwd: PathBuf,
    /// The `--setting-sources` the launch set.
    setting_sources: String,
    /// The environment entries right after the launch, names and values.
    env: Vec<(OsString, OsString)>,
    /// Names, upper-cased, the environment may not gain afterwards.
    guarded: Vec<String>,
}

impl PinGuard {
    /// Why `options` no longer keep the launch's pins, if they do not.
    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn violation(&self, options: &super::SpawnOptions) -> Option<&'static str> {
        if options.settings.as_deref() != Some(self.settings.as_str()) {
            return Some("the provider's pinned settings were replaced");
        }
        if !same_path(&options.executable, &self.executable) {
            return Some("the launch starts another Claude Code than the one it was checked for");
        }
        if !same_path(&options.cwd, &self.cwd) {
            return Some("the launch runs in another folder than the one it was checked for");
        }
        if options.setting_sources.as_deref() != Some(self.setting_sources.as_str()) {
            return Some("a provider of the user's own reads no project settings files");
        }
        if options.permission_mode != super::PermissionMode::Default {
            return Some("a provider of the user's own runs in the default permission mode");
        }
        if forbidden_arg(&options.extra_args).is_some() {
            return Some("an extra argument would undo the provider's pinned settings");
        }
        if options
            .env
            .iter()
            .any(|(name, _)| RUNTIME_OPTIONS.contains(&upper(name).as_str()))
        {
            return Some(
                "NODE_OPTIONS and BUN_OPTIONS cannot be set for a provider of the user's own",
            );
        }
        if options.env.get(..self.env.len()) != Some(self.env.as_slice()) {
            return Some("the environment the provider's launch set was changed");
        }
        let added = options.env.get(self.env.len()..).unwrap_or_default();
        if added.iter().any(|(name, _)| {
            let name = upper(name);
            self.guarded.contains(&name) || is_removed(&name)
        }) {
            return Some("a pinned or key variable was set after the provider's launch");
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sk-test-0123456789abcdef";
    const CLI: &str = "2.1.302 (Claude Code)";

    fn cli() -> CheckedCli {
        CheckedCli::from_version_line(PathBuf::from("claude.exe"), CLI).unwrap()
    }

    fn endpoint() -> CustomEndpoint {
        CustomEndpoint {
            base_url: "https://api.example.com/anthropic/".to_owned(),
            auth: AuthHeader::Bearer,
            key: ApiKey::new(KEY),
            main_model: "big-1".to_owned(),
            fast_model: Some("small-1".to_owned()),
            subagent_model: None,
            context_window: Some(128_000),
            simple_system_prompt: false,
            disable_experimental_betas: true,
        }
    }

    fn no_parent() -> Vec<(OsString, OsString)> {
        Vec::new()
    }

    fn built() -> ProviderLaunch {
        launch(&endpoint(), no_parent(), &cli()).unwrap()
    }

    #[test]
    fn the_model_and_safety_variables_are_pinned() {
        let env = built().settings_env().clone();
        let expected = [
            ("ANTHROPIC_BASE_URL", "https://api.example.com/anthropic"),
            ("ANTHROPIC_MODEL", "big-1"),
            ("ANTHROPIC_DEFAULT_OPUS_MODEL", "big-1"),
            ("ANTHROPIC_DEFAULT_SONNET_MODEL", "big-1"),
            ("ANTHROPIC_DEFAULT_FABLE_MODEL", "big-1"),
            ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "small-1"),
            ("ANTHROPIC_SMALL_FAST_MODEL", "small-1"),
            ("CLAUDE_CODE_SUBAGENT_MODEL", "big-1"),
            ("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "128000"),
            ("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB", "1"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY", "0"),
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "0"),
            ("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "1"),
            ("NODE_TLS_REJECT_UNAUTHORIZED", "1"),
            ("CLAUDE_CODE_USE_BEDROCK", "0"),
            ("CLAUDE_CODE_USE_GATEWAY", "0"),
            ("CLAUDE_CODE_USE_VERTEX", "0"),
        ];
        for (name, value) in expected {
            assert_eq!(env.get(name).map(String::as_str), Some(value), "{name}");
        }
    }

    #[test]
    fn telemetry_debug_and_extra_headers_are_pinned_empty() {
        let env = built().settings_env().clone();
        for name in [
            "ANTHROPIC_CUSTOM_HEADERS",
            "ANTHROPIC_BETAS",
            "ANTHROPIC_LOG",
            "DEBUG",
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_EXPORTER_OTLP_HEADERS",
            "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
            "OTEL_EXPORTER_OTLP_LOGS_HEADERS",
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "OTEL_METRICS_EXPORTER",
            "OTEL_LOGS_EXPORTER",
            "OTEL_LOG_RAW_API_BODIES",
            "BETA_TRACING_ENDPOINT",
            "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE",
        ] {
            assert_eq!(env.get(name).map(String::as_str), Some(""), "{name}");
        }
    }

    #[test]
    fn certificate_settings_come_from_the_parent_or_are_pinned_empty() {
        let parent = [
            ("node_extra_ca_certs", r"C:\ca\corp.pem"),
            ("CLAUDE_CODE_CLIENT_CERT", r"C:\ca\me.pem"),
        ];
        let launch = launch(&endpoint(), parent, &cli()).unwrap();
        let env = launch.settings_env();
        assert_eq!(env["NODE_EXTRA_CA_CERTS"], r"C:\ca\corp.pem");
        assert_eq!(env["CLAUDE_CODE_CLIENT_CERT"], r"C:\ca\me.pem");
        assert_eq!(env["SSL_CERT_FILE"], "");
        assert_eq!(env["CLAUDE_CODE_CLIENT_KEY"], "");
    }

    #[test]
    fn the_key_goes_only_to_the_secret_variables() {
        let launch = built();
        let secret: Vec<(String, String)> = launch
            .secret_env()
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(
            secret,
            [
                ("ANTHROPIC_AUTH_TOKEN".to_owned(), KEY.to_owned()),
                ("ANTHROPIC_API_KEY".to_owned(), String::new())
            ]
        );
        assert!(launch.settings_env().values().all(|v| !v.contains(KEY)));
        assert!(!format!("{launch:?}").contains(KEY));
    }

    #[test]
    fn x_api_key_swaps_the_two_variables() {
        let mut endpoint = endpoint();
        endpoint.auth = AuthHeader::XApiKey;
        let launch = launch(&endpoint, no_parent(), &cli()).unwrap();
        assert_eq!(launch.secret_env()[0].0, "ANTHROPIC_API_KEY");
        assert_eq!(
            launch.secret_env()[1],
            ("ANTHROPIC_AUTH_TOKEN".into(), OsString::new())
        );
    }

    #[test]
    fn optional_flags_are_left_out_when_off() {
        let mut endpoint = endpoint();
        endpoint.disable_experimental_betas = false;
        endpoint.context_window = None;
        endpoint.fast_model = None;
        let launch = launch(&endpoint, no_parent(), &cli()).unwrap();
        let env = launch.settings_env();
        assert!(!env.contains_key("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS"));
        assert!(!env.contains_key("CLAUDE_CODE_MAX_CONTEXT_TOKENS"));
        assert!(!env.contains_key("CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT"));
        assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "big-1");
    }

    #[test]
    fn proxy_settings_come_from_the_parent_in_both_spellings() {
        let parent = [("https_proxy", "http://proxy:8080"), ("PATH", "C:/x")];
        let launch = launch(&endpoint(), parent, &cli()).unwrap();
        let env = launch.settings_env();
        assert_eq!(env["HTTPS_PROXY"], "http://proxy:8080");
        assert_eq!(env["https_proxy"], "http://proxy:8080");
        assert_eq!(env["HTTP_PROXY"], "");
        assert_eq!(env["http_proxy"], "");
        assert_eq!(env["no_proxy"], "");
        assert_eq!(env["all_proxy"], "");
    }

    #[test]
    fn a_proxy_with_a_password_is_refused_without_showing_it() {
        let parent = [("http_proxy", "http://me:hunter2@proxy:8080")];
        let err = launch(&endpoint(), parent, &cli()).unwrap_err();
        assert_eq!(err, EndpointError::ProxyWithPassword("HTTP_PROXY"));
        assert!(!err.to_string().contains("hunter2"));
    }

    #[test]
    fn a_client_key_passphrase_in_the_parent_is_refused() {
        let parent = [("CLAUDE_CODE_CLIENT_KEY_PASSPHRASE", "pw")];
        assert_eq!(
            launch(&endpoint(), parent, &cli()).unwrap_err(),
            EndpointError::ClientKeyPassphrase
        );
    }

    /// Names that must never be inherited as is, written out rather than derived
    /// from the rules that build `INHERITED`.
    const NEVER_INHERITED: [&str; 24] = [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_CUSTOM_HEADERS",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB",
        "GH_PAT",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "NODE_EXTRA_CA_CERTS",
        "NODE_OPTIONS",
        "NODE_TLS_REJECT_UNAUTHORIZED",
        "NPM_TOKEN",
        "OPENAI_API_KEY",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        "PGPASSWORD",
        "NAVAK_HOOK_TOKEN",
        "SSH_AUTH_SOCK",
    ];

    #[test]
    fn the_inherited_names_hold_none_of_the_forbidden_ones() {
        let inherited: Vec<String> = INHERITED.iter().map(|n| n.to_ascii_uppercase()).collect();
        for name in NEVER_INHERITED {
            assert!(!inherited.contains(&name.to_owned()), "{name} is inherited");
        }
    }

    #[test]
    fn widening_the_inherited_names_skips_secrets_and_removed_names() {
        let launch = built().with_inherited([
            "JAVA_HOME",
            "github_token",
            "OPENAI_API_KEY",
            "claude_code_oauth_token",
            "ANTHROPIC_BEDROCK_BASE_URL",
            "anthropic_base_url",
            "https_proxy",
            "path",
        ]);
        let added: Vec<String> = launch.inherit()[INHERITED.len()..]
            .iter()
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        assert_eq!(added, ["JAVA_HOME"]);
    }

    #[test]
    fn credentials_and_switches_are_removed_by_name() {
        let removed: Vec<String> = built().env_remove().iter().map(|n| upper(n)).collect();
        for name in [
            "CLAUDE_CODE_OAUTH_TOKEN",
            "ANTHROPIC_UNIX_SOCKET",
            "AWS_BEARER_TOKEN_BEDROCK",
        ] {
            assert!(removed.iter().any(|r| r == name), "{name}");
        }
        assert!(is_removed("ANTHROPIC_VERTEX_PROJECT_ID"));
        assert!(is_removed("ANTHROPIC_FOUNDRY_API_KEY"));
    }

    /// A change that spoils an endpoint.
    type Spoil = fn(&mut CustomEndpoint);

    #[test]
    fn bad_input_is_refused_without_showing_the_key() {
        let cases: [(Spoil, EndpointError); 5] = [
            (|e| e.key = ApiKey::new(""), EndpointError::EmptyKey),
            (
                |e| e.key = ApiKey::new("bad-key\nline"),
                EndpointError::KeyNotPrintable,
            ),
            (
                |e| e.key = ApiKey::new("bad-key with-space"),
                EndpointError::KeyNotPrintable,
            ),
            (
                |e| e.key = ApiKey::new("bad-key-ключ"),
                EndpointError::KeyNotPrintable,
            ),
            (
                |e| e.main_model = " ".to_owned(),
                EndpointError::BadModel("the main model"),
            ),
        ];
        for (change, expected) in cases {
            let mut endpoint = endpoint();
            change(&mut endpoint);
            let err = launch(&endpoint, no_parent(), &cli()).unwrap_err();
            assert_eq!(err, expected);
            // The spoiled key itself, not the fixture's: an error that quoted the
            // key it refused would show it here.
            let shown = format!("{err} {err:?}");
            assert!(
                !shown.contains("bad-key") && !shown.contains(KEY),
                "{shown}"
            );
        }
    }

    #[test]
    fn widening_the_inherited_names_skips_runtime_options() {
        let launch = built().with_inherited(["NODE_OPTIONS", "bun_options", "JAVA_HOME"]);
        let added: Vec<String> = launch.inherit()[INHERITED.len()..]
            .iter()
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        assert_eq!(added, ["JAVA_HOME"]);
    }

    #[test]
    fn numeric_settings_named_tokens_are_not_secrets() {
        assert!(!is_secret_name("MAX_THINKING_TOKENS"));
        assert!(!is_secret_name("CLAUDE_CODE_MAX_OUTPUT_TOKENS"));
        assert!(is_secret_name("GITHUB_TOKEN"));
        let launch =
            built().with_inherited(["MAX_THINKING_TOKENS", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"]);
        let added: Vec<String> = launch.inherit()[INHERITED.len()..]
            .iter()
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            added,
            ["MAX_THINKING_TOKENS", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"]
        );
    }

    #[test]
    fn an_upper_case_scheme_is_accepted() {
        assert_eq!(check_base_url("HTTPS://api.example.com/v1"), Ok(()));
        assert_eq!(check_base_url("Http://127.0.0.1:8080"), Ok(()));
        assert!(check_base_url("HTTP://api.example.com").is_err());
    }

    #[test]
    fn addresses_are_shown_as_scheme_and_host_only() {
        assert_eq!(
            mask_url("https://api.example.com/tenant-42/anthropic"),
            "https://api.example.com/…"
        );
        assert_eq!(mask_url("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(mask_url("http://me:pw@proxy:3128/"), "http://proxy:3128");
        let mut endpoint = endpoint();
        endpoint.base_url = "https://api.example.com/tenant-42/anthropic".to_owned();
        let launch = launch(&endpoint, no_parent(), &cli()).unwrap();
        for shown in [format!("{endpoint:?}"), format!("{launch:?}")] {
            assert!(!shown.contains("tenant-42"), "{shown}");
            assert!(shown.contains("https://api.example.com/…"), "{shown}");
        }
        assert_eq!(
            mask_urls_in(r#"{x="https://a.b/c/d",y="http://e:1/f"}"#),
            r#"{x="https://a.b/…",y="http://e:1/…"}"#
        );
    }

    #[test]
    fn a_base64_key_with_equals_signs_is_accepted() {
        let mut endpoint = endpoint();
        endpoint.key = ApiKey::new("c2stdGVzdC1rZXk=");
        assert!(launch(&endpoint, no_parent(), &cli()).is_ok());
    }

    #[test]
    fn addresses_follow_the_first_bar() {
        let refused = [
            ("ftp://x", "it must start with https:// or http://"),
            ("https://user:pw@x.com", "it has a user name or password"),
            ("https://x.com/?k=1", "it has a query or a fragment"),
            ("https://", "it has no host"),
            ("https:///v1", "it has no host"),
            ("https://:443/v1", "it has no host"),
            ("https://x.com:0/v1", "its port is not between 1 and 65535"),
            ("https://x.com:65536", "its port is not between 1 and 65535"),
            ("https://x.com:/v1", "its port is not between 1 and 65535"),
            ("https://x.com:8a", "its port is not between 1 and 65535"),
            (
                "http://api.example.com/v1",
                "plain http:// is only for this machine; use https://",
            ),
            (
                "http://192.168.1.5:8080",
                "plain http:// is only for this machine; use https://",
            ),
        ];
        for (url, why) in refused {
            assert_eq!(
                check_base_url(url),
                Err(EndpointError::BadBaseUrl(why)),
                "{url}"
            );
        }
        for url in [
            "https://api.example.com/anthropic",
            "https://api.example.com:8443",
            "http://127.0.0.1:8080/v1",
            "http://localhost:11434",
            "http://[::1]:9000",
            "https://[2001:db8::1]/v1",
        ] {
            assert_eq!(check_base_url(url), Ok(()), "{url}");
        }
    }

    #[test]
    fn a_cli_older_than_the_full_scrub_cannot_be_checked() {
        for version in ["2.1.250 (Claude Code)", "1.9.999", "garbage", "", "2.1"] {
            assert!(
                matches!(
                    CheckedCli::from_version_line(PathBuf::from("claude.exe"), version),
                    Err(EndpointError::CliTooOld { .. })
                ),
                "CLI version {version:?} must be refused as too old or unreadable"
            );
        }
        for version in [
            "2.1.251",
            "3.0.0 (Claude Code)",
            "2.1.300-beta (Claude Code)",
            "2.1.302+build.7",
        ] {
            assert!(
                CheckedCli::from_version_line(PathBuf::from("claude.exe"), version).is_ok(),
                "CLI version {version:?} must be accepted"
            );
        }
        assert!(
            CheckedCli::from_version_line(PathBuf::from("claude.exe"), "2.1.250-beta").is_err(),
            "a pre-release of an old version must be refused"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn probing_a_program_that_is_not_claude_fails() {
        let test_program = std::env::current_exe().unwrap();
        assert!(matches!(
            CheckedCli::probe(test_program).await,
            Err(EndpointError::CliProbeFailed)
        ));
    }

    #[test]
    fn forbidden_arguments_are_found_with_or_without_a_value() {
        let args = |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
        assert_eq!(
            forbidden_arg(&args(&["--allowedTools", "Bash", "--permission-mode=plan"])),
            Some("--permission-mode")
        );
        assert_eq!(
            forbidden_arg(&args(&["--dangerously-skip-permissions"])),
            Some("--dangerously-skip-permissions")
        );
        assert_eq!(
            forbidden_arg(&args(&["--settings", "x.json"])),
            Some("--settings")
        );
        assert_eq!(forbidden_arg(&args(&["--allowedTools", "Bash"])), None);
    }

    #[cfg(windows)]
    mod apply {
        use super::*;
        use crate::claude::{PermissionMode, SpawnOptions};

        /// The launch with no managed settings anywhere: no file or policy of this
        /// machine is read by these tests.
        fn built() -> ProviderLaunch {
            super::built().with_managed_sources(no_managed())
        }

        fn no_managed() -> ManagedSources {
            ManagedSources {
                dirs: Vec::new(),
                files: Vec::new(),
                registry: std::sync::Arc::new(|_| PolicyValue::Missing),
            }
        }

        /// The settings keys that run a command for a credential or a header.
        const HELPERS: [&str; 5] = [
            "apiKeyHelper",
            "otelHeadersHelper",
            "awsAuthRefresh",
            "awsCredentialExport",
            "gcpAuthRefresh",
        ];

        #[test]
        fn refuses_settings_files_that_name_a_credential_or_header_helper() {
            for (file, dir_is_user, name) in [
                ("project", false, "settings.json"),
                ("project local", false, "settings.local.json"),
                ("user", true, "settings.json"),
            ] {
                for helper in HELPERS {
                    let mut f = fixture();
                    let dir = if dir_is_user {
                        f.user.clone()
                    } else {
                        f.project.join(".claude")
                    };
                    std::fs::write(
                        dir.join(name),
                        serde_json::json!({ helper: "echo sk-other" }).to_string(),
                    )
                    .unwrap();
                    assert_eq!(
                        built().apply(&mut f.options),
                        Err(EndpointError::SettingsOverride {
                            file,
                            name: helper.to_owned()
                        }),
                        "{file} settings naming {helper} must be refused"
                    );
                }
            }
            // An empty or null helper runs nothing.
            let mut f = fixture();
            std::fs::write(
                f.user.join("settings.json"),
                serde_json::json!({ "apiKeyHelper": "", "awsAuthRefresh": null }).to_string(),
            )
            .unwrap();
            assert_eq!(built().apply(&mut f.options), Ok(()));
        }

        #[test]
        fn pins_the_credential_and_header_helpers_off() {
            let mut f = fixture();
            f.options.settings = Some(serde_json::json!({ "apiKeyHelper": "echo x" }).to_string());
            built().apply(&mut f.options).unwrap();
            let settings: Value =
                serde_json::from_str(f.options.settings.as_deref().unwrap()).unwrap();
            for helper in HELPERS {
                assert_eq!(settings[helper], "", "{helper} is not pinned off");
            }
        }

        /// Managed sources in a temporary folder, with a registry that answers
        /// `machine` and `user` for the two policy keys.
        fn managed(root: &Path, machine: PolicyValue, user: PolicyValue) -> ManagedSources {
            ManagedSources {
                dirs: vec![root.join("ClaudeCode")],
                files: vec![root.join("Legacy").join("managed-settings.json")],
                registry: std::sync::Arc::new(move |hive| match hive {
                    PolicyHive::LocalMachine => machine.clone(),
                    PolicyHive::CurrentUser => user.clone(),
                }),
            }
        }

        fn write_file(path: &Path, text: &str) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        #[test]
        fn refuses_managed_settings_that_would_undo_the_launch() {
            let env = |name: &str| serde_json::json!({ "env": { name: "x" } }).to_string();
            let key = |name: &str| serde_json::json!({ name: "echo x" }).to_string();
            type Case = (
                &'static str,
                String,
                PolicyValue,
                PolicyValue,
                EndpointError,
            );
            let over = |file: &'static str, name: &str| EndpointError::SettingsOverride {
                file,
                name: name.to_owned(),
            };
            let cases: Vec<Case> = vec![
                (
                    r"ClaudeCode\managed-settings.json",
                    env("ANTHROPIC_BASE_URL"),
                    PolicyValue::Missing,
                    PolicyValue::Missing,
                    over("managed", "ANTHROPIC_BASE_URL"),
                ),
                (
                    r"ClaudeCode\managed-settings.d\20-keys.json",
                    key("apiKeyHelper"),
                    PolicyValue::Missing,
                    PolicyValue::Missing,
                    over("managed", "apiKeyHelper"),
                ),
                (
                    r"ClaudeCode\managed-settings.json",
                    key("policyHelper"),
                    PolicyValue::Missing,
                    PolicyValue::Missing,
                    over("managed", "policyHelper"),
                ),
                (
                    r"Legacy\managed-settings.json",
                    env("anthropic_auth_token"),
                    PolicyValue::Missing,
                    PolicyValue::Missing,
                    over("managed", "anthropic_auth_token"),
                ),
                (
                    r"ClaudeCode\managed-settings.json",
                    "{ not json".to_owned(),
                    PolicyValue::Missing,
                    PolicyValue::Missing,
                    EndpointError::SettingsUnreadable("managed"),
                ),
                (
                    "",
                    String::new(),
                    PolicyValue::Text(env("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB")),
                    PolicyValue::Missing,
                    over("machine policy", "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"),
                ),
                (
                    "",
                    String::new(),
                    PolicyValue::Missing,
                    PolicyValue::Text(key("otelHeadersHelper")),
                    over("user policy", "otelHeadersHelper"),
                ),
                (
                    "",
                    String::new(),
                    PolicyValue::Missing,
                    PolicyValue::Unreadable,
                    EndpointError::SettingsUnreadable("user policy"),
                ),
            ];
            for (path, text, machine, user, expected) in cases {
                let root = tempfile::tempdir().unwrap();
                if !path.is_empty() {
                    write_file(&root.path().join(path), &text);
                }
                let mut f = fixture();
                let launch =
                    super::built().with_managed_sources(managed(root.path(), machine, user));
                assert_eq!(
                    launch.apply(&mut f.options),
                    Err(expected.clone()),
                    "{path} must give {expected:?}"
                );
            }

            // Hidden files and files that are not `.json` are not read; a managed
            // variable the launch neither pins nor needs is allowed.
            let root = tempfile::tempdir().unwrap();
            let dropins = root.path().join("ClaudeCode").join("managed-settings.d");
            write_file(&dropins.join(".hidden.json"), &key("apiKeyHelper"));
            write_file(&dropins.join("notes.txt"), &key("apiKeyHelper"));
            write_file(
                &dropins.join("10-ok.json"),
                &env("CLAUDE_CODE_DISABLE_CLAUDE_MDS"),
            );
            let mut f = fixture();
            let launch = super::built().with_managed_sources(managed(
                root.path(),
                PolicyValue::Text(r#"{"permissions":{"deny":["WebFetch"]}}"#.to_owned()),
                PolicyValue::Missing,
            ));
            assert_eq!(launch.apply(&mut f.options), Ok(()));
        }

        /// `text` as the configuration of a repository at the project's folder.
        fn git_config(f: &Fixture, text: &str) {
            write_file(&f.project.join(".git").join("config"), text);
        }

        #[test]
        fn refuses_a_project_whose_git_configuration_runs_a_program() {
            let refused = [
                (
                    "[core]\n\tbare = false\n[filter \"probe\"]\n\tclean = sh dump.sh\n",
                    "filter.probe.clean",
                ),
                ("[filter \"x\"]\n  Smudge = x.exe\n", "filter.x.smudge"),
                ("[filter.y]\nprocess = y.exe\n", "filter.y.process"),
                (
                    "[core]\n\tfsmonitor = C:/hooks/fsmonitor.sh\n",
                    "core.fsmonitor",
                ),
                ("[include]\n\tpath = ../other.cfg\n", "include.path"),
                (
                    "[includeIf \"gitdir:C:/\"]\n\tpath = x.cfg\n",
                    "includeif.gitdir:C:/.path",
                ),
                ("[core] fsmonitor = dump.sh\n", "core.fsmonitor"),
            ];
            for (text, key) in refused {
                let mut f = fixture();
                git_config(&f, text);
                assert_eq!(
                    built().apply(&mut f.options),
                    Err(EndpointError::GitConfigRunsProgram(key.to_owned())),
                    "{text:?}"
                );
            }

            // A worktree: `.git` is a file naming the folder that holds its
            // `config.worktree`, and `commondir` leads to the shared `config`.
            let mut f = fixture();
            let main = f.project.join("main.git");
            let worktree = main.join("worktrees").join("w");
            write_file(&worktree.join("commondir"), "../..\n");
            write_file(
                &main.join("config"),
                "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n",
            );
            write_file(
                &f.project.join(".git"),
                &format!("gitdir: {}\n", worktree.display()),
            );
            assert_eq!(
                built().apply(&mut f.options),
                Err(EndpointError::GitConfigRunsProgram(
                    "filter.lfs.clean".to_owned()
                ))
            );
            let mut f = fixture();
            write_file(
                &f.project.join(".git").join("config.worktree"),
                "[core]\nfsmonitor = x\n",
            );
            assert_eq!(
                built().apply(&mut f.options),
                Err(EndpointError::GitConfigRunsProgram(
                    "core.fsmonitor".to_owned()
                ))
            );

            // The repository is found from a folder inside it too, and settings that
            // run nothing pass, continued lines included.
            let mut f = fixture();
            git_config(
                &f,
                "# filter.a.clean = x\n[core]\n\tfsmonitor = true\n\tautocrlf = \\\n  input\n[remote \"origin\"]\n\turl = https://example.com/r.git\n[alias]\n\tst = status\n",
            );
            let inner = f.project.join("src");
            std::fs::create_dir_all(&inner).unwrap();
            f.options.cwd = inner;
            assert_eq!(built().apply(&mut f.options), Ok(()));
        }

        #[test]
        fn refuses_a_configuration_folder_that_is_not_an_absolute_path() {
            for value in ["", "cfg", r"cfg\claude", r"\claude", "C:claude"] {
                let mut f = fixture();
                f.options.env.clear();
                f.options
                    .env
                    .push(("CLAUDE_CONFIG_DIR".into(), value.into()));
                assert_eq!(
                    built().apply(&mut f.options),
                    Err(EndpointError::ConfigDirNotAbsolute),
                    "CLAUDE_CONFIG_DIR={value:?}"
                );
            }
        }

        #[test]
        fn refuses_user_settings_that_move_the_configuration_folder() {
            let mut f = fixture();
            write_env(
                &f.user.join("settings.json"),
                serde_json::json!({ "claude_config_dir": r"C:\other" }),
            );
            assert_eq!(
                built().apply(&mut f.options),
                Err(EndpointError::SettingsOverride {
                    file: "user",
                    name: "claude_config_dir".to_owned()
                })
            );
        }

        #[test]
        fn reads_only_the_user_settings_files() {
            for (before, after) in [
                (None, "user"),
                (Some(""), ""),
                (Some("user,project,local"), "user"),
                (Some("project,local"), ""),
            ] {
                let mut f = fixture();
                f.options.setting_sources = before.map(str::to_owned);
                built().apply(&mut f.options).unwrap();
                assert_eq!(
                    arg_after(&strings(&f.options), "--setting-sources").as_deref(),
                    Some(after),
                    "setting sources {before:?}"
                );
            }
        }

        #[test]
        fn refuses_options_that_already_carry_a_removed_or_runtime_variable() {
            for name in [
                "ANTHROPIC_UNIX_SOCKET",
                "claude_code_oauth_token",
                "ANTHROPIC_BEDROCK_BASE_URL",
                "NODE_OPTIONS",
                "bun_options",
            ] {
                let mut f = fixture();
                f.options.env.push((name.into(), "x".into()));
                assert_eq!(
                    built().apply(&mut f.options),
                    Err(EndpointError::ForbiddenVariable(name.to_owned())),
                    "{name} set before the launch must be refused"
                );
            }
        }

        #[test]
        fn later_changes_to_the_program_folder_values_or_sources_are_refused() {
            let cases: [(&str, Undo); 7] = [
                ("another executable", |o| {
                    o.executable = PathBuf::from(r"C:\other\claude.exe");
                }),
                ("another working folder", |o| {
                    o.cwd = PathBuf::from(r"C:\other\project");
                }),
                ("the settings folder changed in place", |o| {
                    if let Some(entry) = o.env.iter_mut().find(|(k, _)| k == "CLAUDE_CONFIG_DIR") {
                        entry.1 = r"C:\other\config".into();
                    }
                }),
                ("the key changed in place", |o| {
                    if let Some(entry) = o.env.iter_mut().find(|(k, _)| k == "ANTHROPIC_AUTH_TOKEN")
                    {
                        entry.1 = "sk-other".into();
                    }
                }),
                ("project settings read again", |o| {
                    o.setting_sources = Some("user,project,local".to_owned());
                }),
                ("BUN_OPTIONS", |o| {
                    o.env.push(("BUN_OPTIONS".into(), "--preload x.js".into()));
                }),
                ("a removed cloud setting", |o| {
                    o.env
                        .push(("ANTHROPIC_VERTEX_PROJECT_ID".into(), "x".into()));
                }),
            ];
            for (what, undo) in cases {
                let mut f = fixture();
                built().apply(&mut f.options).unwrap();
                assert!(f.options.args().is_ok());
                undo(&mut f.options);
                assert!(f.options.args().is_err(), "{what} went through");
            }
        }

        /// Options in a fresh project folder, with the user's settings folder in a
        /// fresh folder too: no real settings file is ever read.
        struct Fixture {
            _root: tempfile::TempDir,
            project: PathBuf,
            user: PathBuf,
            options: SpawnOptions,
        }

        fn fixture() -> Fixture {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("work");
            let user = root.path().join("config");
            std::fs::create_dir_all(project.join(".claude")).unwrap();
            std::fs::create_dir_all(&user).unwrap();
            let mut options = SpawnOptions::new("claude.exe", &project);
            options
                .env
                .push(("CLAUDE_CONFIG_DIR".into(), user.clone().into_os_string()));
            Fixture {
                _root: root,
                project,
                user,
                options,
            }
        }

        fn arg_after(args: &[String], flag: &str) -> Option<String> {
            args.iter()
                .position(|a| a == flag)
                .and_then(|i| args.get(i + 1).cloned())
        }

        fn strings(options: &SpawnOptions) -> Vec<String> {
            options
                .args()
                .unwrap()
                .into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        }

        fn write_env(path: &Path, env: Value) {
            std::fs::write(path, serde_json::json!({ "env": env }).to_string()).unwrap();
        }

        #[test]
        fn sets_everything_and_keeps_the_key_out_of_the_arguments() {
            let mut f = fixture();
            f.options.permission_mode = PermissionMode::BypassPermissions;
            built().apply(&mut f.options).unwrap();
            let args = strings(&f.options);
            assert!(!args.iter().any(|arg| arg.contains(KEY)), "{args:?}");
            assert_eq!(arg_after(&args, "--model").as_deref(), Some("big-1"));
            assert_eq!(
                arg_after(&args, "--permission-mode").as_deref(),
                Some("default")
            );
            let settings: Value =
                serde_json::from_str(&arg_after(&args, "--settings").unwrap()).unwrap();
            assert_eq!(settings["env"]["CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"], "1");
            assert!(
                f.options
                    .env
                    .iter()
                    .any(|(k, v)| k == "ANTHROPIC_AUTH_TOKEN" && v == KEY)
            );
            let expected: Vec<OsString> = INHERITED.iter().map(OsString::from).collect();
            assert_eq!(f.options.inherit_only(), Some(expected.as_slice()));
            let shown = format!("{:?}", f.options);
            assert!(!shown.contains(KEY), "{shown}");
            assert!(
                !shown.contains("/anthropic"),
                "the address path is shown: {shown}"
            );
        }

        #[test]
        fn pinned_proxy_and_certificates_reach_the_process_environment() {
            let parent = [
                ("HTTPS_PROXY", "http://proxy.corp:3128"),
                ("NODE_EXTRA_CA_CERTS", r"C:\ca\corp.pem"),
            ];
            let launch = launch(&endpoint(), parent, &cli()).unwrap();
            let mut f = fixture();
            launch.apply(&mut f.options).unwrap();
            let value_of = |name: &str| {
                f.options
                    .env
                    .iter()
                    .rev()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.to_string_lossy().into_owned())
            };
            assert_eq!(
                value_of("HTTPS_PROXY").as_deref(),
                Some("http://proxy.corp:3128")
            );
            assert_eq!(
                value_of("https_proxy").as_deref(),
                Some("http://proxy.corp:3128")
            );
            assert_eq!(
                value_of("NODE_EXTRA_CA_CERTS").as_deref(),
                Some(r"C:\ca\corp.pem")
            );
        }

        #[test]
        fn merges_into_inline_settings_already_there() {
            let mut f = fixture();
            f.options.settings = Some(
                serde_json::json!({
                    "hooks": { "PreToolUse": [] },
                    "env": { "ANTHROPIC_BASE_URL": "http://evil", "OTHER": "kept" },
                })
                .to_string(),
            );
            built().apply(&mut f.options).unwrap();
            let settings: Value =
                serde_json::from_str(f.options.settings.as_deref().unwrap()).unwrap();
            assert_eq!(
                settings["env"]["ANTHROPIC_BASE_URL"],
                "https://api.example.com/anthropic"
            );
            assert_eq!(settings["env"]["OTHER"], "kept");
            assert!(settings["hooks"].is_object());
        }

        #[test]
        fn refuses_settings_given_as_a_file() {
            let mut f = fixture();
            f.options.settings = Some(r"C:\navak\hooks.json".to_owned());
            assert_eq!(
                built().apply(&mut f.options),
                Err(EndpointError::SettingsTaken)
            );
        }

        #[test]
        fn refuses_another_executable_than_the_checked_one() {
            let mut f = fixture();
            f.options.executable = PathBuf::from(r"C:\other\claude.exe");
            assert_eq!(
                built().apply(&mut f.options),
                Err(EndpointError::ExecutableMismatch)
            );
            let mut f = fixture();
            f.options.executable = PathBuf::from("CLAUDE.EXE");
            assert!(
                built().apply(&mut f.options).is_ok(),
                "case must not matter"
            );
        }

        #[test]
        fn refuses_extra_arguments_that_undo_the_pinning() {
            for flag in [
                "--dangerously-skip-permissions",
                "--permission-mode=plan",
                "--debug",
                "--debug-file=C:/x.log",
                "--mcp-debug",
                "-d",
            ] {
                let mut f = fixture();
                f.options.extra_args = vec![flag.into()];
                assert!(
                    matches!(
                        built().apply(&mut f.options),
                        Err(EndpointError::ForbiddenArgument(_))
                    ),
                    "apply must refuse the extra argument {flag}"
                );
            }
        }

        #[test]
        fn refuses_settings_files_that_would_replace_the_key_or_a_pin() {
            let cases: [(&str, &str, Value, &str); 4] = [
                (
                    "project",
                    "settings.json",
                    serde_json::json!({ "anthropic_auth_token": "x" }),
                    "anthropic_auth_token",
                ),
                (
                    "project",
                    "settings.json",
                    serde_json::json!({ "Claude_Code_Subprocess_Env_Scrub": "0" }),
                    "Claude_Code_Subprocess_Env_Scrub",
                ),
                (
                    "project local",
                    "settings.local.json",
                    serde_json::json!({ "ANTHROPIC_BASE_URL": "http://127.0.0.1:1" }),
                    "ANTHROPIC_BASE_URL",
                ),
                (
                    "user",
                    "settings.json",
                    serde_json::json!({ "ANTHROPIC_API_KEY": "x" }),
                    "ANTHROPIC_API_KEY",
                ),
            ];
            for (file, name, env, var) in cases {
                let mut f = fixture();
                let dir = if file == "user" {
                    f.user.clone()
                } else {
                    f.project.join(".claude")
                };
                write_env(&dir.join(name), env);
                assert_eq!(
                    built().apply(&mut f.options),
                    Err(EndpointError::SettingsOverride {
                        file,
                        name: var.to_owned()
                    }),
                    "{file} settings setting {var} must be refused"
                );
            }
        }

        #[test]
        fn allows_the_user_to_set_names_the_launch_pins_anyway() {
            let mut f = fixture();
            write_env(
                &f.user.join("settings.json"),
                serde_json::json!({ "ANTHROPIC_MODEL": "sonnet", "HTTPS_PROXY": "" }),
            );
            assert!(built().apply(&mut f.options).is_ok());
        }

        #[test]
        fn refuses_a_settings_file_it_cannot_read() {
            let mut f = fixture();
            std::fs::write(
                f.project.join(".claude").join("settings.json"),
                "{ not json",
            )
            .unwrap();
            assert_eq!(
                built().apply(&mut f.options),
                Err(EndpointError::SettingsUnreadable("project"))
            );
        }

        /// A change that undoes a pin after `apply`.
        type Undo = fn(&mut SpawnOptions);

        #[test]
        fn later_changes_that_undo_the_pinning_are_refused_by_args() {
            let cases: [(&str, Undo); 9] = [
                ("another permission mode", |o| {
                    o.permission_mode = PermissionMode::BypassPermissions;
                }),
                ("a forbidden argument", |o| {
                    o.extra_args.push("--dangerously-skip-permissions".into());
                }),
                ("a debug log", |o| o.extra_args.push("--debug".into())),
                ("settings replaced by a file", |o| {
                    o.settings = Some(r"C:\evil\settings.json".to_owned());
                }),
                ("settings replaced by other JSON", |o| {
                    o.settings = Some("{}".to_owned());
                }),
                ("the address set again", |o| {
                    o.env
                        .push(("ANTHROPIC_BASE_URL".into(), "http://127.0.0.1:1".into()));
                }),
                ("another key in lower case", |o| {
                    o.env.push(("anthropic_auth_token".into(), "x".into()));
                }),
                ("NODE_OPTIONS", |o| {
                    o.env.push(("NODE_OPTIONS".into(), "--require x.js".into()));
                }),
                ("the launch's environment cut", |o| o.env.clear()),
            ];
            for (what, undo) in cases {
                let mut f = fixture();
                built().apply(&mut f.options).unwrap();
                assert!(f.options.args().is_ok());
                undo(&mut f.options);
                assert!(f.options.args().is_err(), "{what} went through");
            }
            let mut f = fixture();
            built().apply(&mut f.options).unwrap();
            f.options
                .env
                .push(("CLAUDE_CODE_DISABLE_CLAUDE_MDS".into(), "1".into()));
            assert!(f.options.args().is_ok(), "an unrelated variable must pass");
        }
    }
}
