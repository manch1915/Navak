//! Contract types of the shared MCP gateway: what a server is, how it is reached, how it is
//! shared between sessions, and how its state is reported.
//!
//! The gateway runs each configured MCP server once and exposes it to every session at
//! `http://127.0.0.1:<port>/<server>/mcp`. These types are the configuration it reads and the
//! status it reports; they carry no behaviour beyond validation and defaults.
//!
//! Secrets are never part of these types. A server lists only the *names* of the environment
//! variables or HTTP headers whose values come from the secret store when it starts.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::{ResourceTotals, Timestamp};

/// A native browser port or grant is a canonical lowercase, hyphenated UUID.
pub fn is_native_browser_id(text: &str) -> bool {
    text.len() == 36 && uuid::Uuid::parse_str(text).is_ok_and(|id| id.to_string() == text)
}

/// Catalog text presented to Codex for a session's native browser tab list.
pub const BROWSER_TABS_DESCRIPTION: &str = "List your tabs and paired browser ports.";
/// Catalog text presented to Codex for opening a native blank tab.
pub const BROWSER_OPEN_DESCRIPTION: &str =
    "Open a blank background tab in your group on the selected browser.";

/// Catalog description of the session-bound layout operation.
pub const BROWSER_LAYOUT_DESCRIPTION: &str =
    "Read CSS viewport dimensions from your open local project preview.";
/// Catalog and consent description for the one pending private document read.
pub const BROWSER_SNAPSHOT_DESCRIPTION: &str = "Request a one-time owner decision to read the accessibility tree of this private local preview document.";

/// Optional projection settings of the local accessibility tree.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BrowserSnapshotArgs {
    /// Include only interactive controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive_only: Option<bool>,
    /// Deepest displayed level, limited to 64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u8>,
}

/// Catalog description of the session-bound viewport operation.
pub const BROWSER_VIEWPORT_DESCRIPTION: &str =
    "Set the device size of your separate local project preview tab.";

/// Catalog description of the session-bound selection operation.
pub const BROWSER_PICKED_DESCRIPTION: &str = "Read the last element your owner picked and delivered to this session, or null. Includes its tag, structural selector and optionally inner structural markup. A trailing … means content was omitted.";

/// Catalog description of the session-bound development server operation.
pub const DEVSERVER_DESCRIPTION: &str = "Manage the session's reviewed local server. Status returns opaque references. Each log read consumes a separate owner decision for this session, run and error filter.";

/// Longest accepted [`ServerName`], in bytes.
pub const MAX_SERVER_NAME_LEN: usize = 64;

/// Name of an MCP server, unique within a gateway.
///
/// It becomes a URL path segment (`/<name>/mcp`), so it is restricted to `[a-z0-9_-]`, one to
/// [`MAX_SERVER_NAME_LEN`] characters. Construction validates; there is no way to hold an
/// invalid name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerName(String);

/// Why a string is not a valid [`ServerName`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServerNameError {
    /// The name is empty.
    #[error("server name is empty")]
    Empty,
    /// The name is longer than [`MAX_SERVER_NAME_LEN`].
    #[error("server name is longer than {MAX_SERVER_NAME_LEN} characters")]
    TooLong,
    /// The name contains a character outside `[a-z0-9_-]`.
    #[error("server name may contain only a-z, 0-9, '_' and '-', found {0:?}")]
    InvalidChar(char),
}

impl ServerName {
    /// Validates `name` and wraps it.
    ///
    /// # Errors
    ///
    /// Returns a [`ServerNameError`] if the name is empty, too long or contains a character
    /// outside `[a-z0-9_-]`.
    pub fn new(name: impl Into<String>) -> Result<Self, ServerNameError> {
        let name = name.into();
        if name.is_empty() {
            return Err(ServerNameError::Empty);
        }
        if name.len() > MAX_SERVER_NAME_LEN {
            return Err(ServerNameError::TooLong);
        }
        if let Some(bad) = name
            .chars()
            .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-'))
        {
            return Err(ServerNameError::InvalidChar(bad));
        }
        Ok(Self(name))
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ServerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// Hash, Eq and Ord derive from the inner string, so lookups by `&str` are consistent.
impl std::borrow::Borrow<str> for ServerName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ServerName {
    type Error = ServerNameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<ServerName> for String {
    fn from(value: ServerName) -> Self {
        value.0
    }
}

/// How the gateway reaches an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Transport {
    /// A child process speaking MCP over its stdin and stdout.
    Stdio {
        /// Program to run. A bare name is looked up on `PATH`, including `.cmd` shims.
        command: String,
        /// Arguments. Never put secrets here: command lines are visible to every process.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Working directory; the engine's own when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
        /// Extra environment variables with non-secret values.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        /// Names of environment variables whose values are read from the secret store at start.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        secret_env: Vec<String>,
    },
    /// A remote or local server speaking MCP streamable HTTP.
    Http {
        /// Endpoint URL, e.g. `https://example.com/mcp`.
        url: String,
        /// Extra request headers with non-secret values.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        /// Names of request headers whose values are read from the secret store at start.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        secret_headers: Vec<String>,
    },
}

/// How one server is shared between sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    /// Any number of requests at once, from any session (search, documentation).
    #[default]
    Parallel,
    /// One request at a time; the rest wait in a queue (browser, Telegram).
    Serial,
    /// Held by one session until it lets go; other sessions wait.
    Exclusive,
}

/// Default for [`ServerSpec::idle_stop_seconds`]: ten minutes.
pub const DEFAULT_IDLE_STOP_SECONDS: u64 = 600;
/// Default for [`ServerSpec::call_timeout_seconds`]: five minutes.
pub const DEFAULT_CALL_TIMEOUT_SECONDS: u64 = 300;
/// Default for [`ServerSpec::queue_limit`].
pub const DEFAULT_QUEUE_LIMIT: u32 = 32;
/// Default for [`ServerSpec::queue_timeout_seconds`]: ten minutes.
pub const DEFAULT_QUEUE_TIMEOUT_SECONDS: u64 = 600;
/// Default for [`ServerSpec::lease_idle_seconds`]: two minutes.
pub const DEFAULT_LEASE_IDLE_SECONDS: u64 = 120;
/// Default for [`ServerSpec::start_timeout_seconds`]: three minutes, because `npx` on a loaded
/// machine with a cold package cache has been seen to need ninety seconds.
pub const DEFAULT_START_TIMEOUT_SECONDS: u64 = 180;
/// Default for [`ServerSpec::cancel_grace_seconds`].
pub const DEFAULT_CANCEL_GRACE_SECONDS: u64 = 5;

/// One MCP server the gateway can run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSpec {
    /// Unique name; also the URL path segment.
    pub name: ServerName,
    /// How to reach the server.
    pub transport: Transport,
    /// Require an owner-installed native OAuth grant for this HTTP server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub oauth: bool,
    /// How the server is shared between sessions.
    #[serde(default)]
    pub policy: Policy,
    /// Whether the gateway serves this server at all.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Available only through explicitly named profiles, as for a project-local server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub named_profiles_only: bool,
    /// Stop the server after this many seconds without requests. `0` keeps it running.
    #[serde(default = "default_idle_stop_seconds")]
    pub idle_stop_seconds: u64,
    /// Give up on one upstream request after this many seconds. `0` waits forever.
    #[serde(default = "default_call_timeout_seconds")]
    pub call_timeout_seconds: u64,
    /// Most requests allowed to wait for a `serial` or `exclusive` server.
    #[serde(default = "default_queue_limit")]
    pub queue_limit: u32,
    /// Give up on a request that waited this many seconds in the queue of a `serial` or
    /// `exclusive` server, or for a failing server's next start. `0` waits forever. Separate
    /// from the call timeout, so a long queue does not eat the time of the call itself.
    #[serde(default = "default_queue_timeout_seconds")]
    pub queue_timeout_seconds: u64,
    /// An `exclusive` server is released when its holder made no call for this many seconds
    /// and someone else is waiting. `0` holds it until released explicitly or the session ends.
    #[serde(default = "default_lease_idle_seconds")]
    pub lease_idle_seconds: u64,
    /// Longest wait for a started server to finish its handshake.
    #[serde(default = "default_start_timeout_seconds")]
    pub start_timeout_seconds: u64,
    /// After a call to a `serial` or `exclusive` server is cancelled or times out, the server
    /// stays reserved this long for the server to answer the old request. Without an answer a
    /// stdio server is restarted and an HTTP server gets a new connection. `0` does not wait.
    #[serde(default = "default_cancel_grace_seconds")]
    pub cancel_grace_seconds: u64,
}

impl ServerSpec {
    /// A spec with the given name and transport and every other field at its default.
    pub fn new(name: ServerName, transport: Transport) -> Self {
        Self {
            name,
            transport,
            oauth: false,
            policy: Policy::default(),
            enabled: true,
            named_profiles_only: false,
            idle_stop_seconds: DEFAULT_IDLE_STOP_SECONDS,
            call_timeout_seconds: DEFAULT_CALL_TIMEOUT_SECONDS,
            queue_limit: DEFAULT_QUEUE_LIMIT,
            queue_timeout_seconds: DEFAULT_QUEUE_TIMEOUT_SECONDS,
            lease_idle_seconds: DEFAULT_LEASE_IDLE_SECONDS,
            start_timeout_seconds: DEFAULT_START_TIMEOUT_SECONDS,
            cancel_grace_seconds: DEFAULT_CANCEL_GRACE_SECONDS,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_idle_stop_seconds() -> u64 {
    DEFAULT_IDLE_STOP_SECONDS
}

fn default_call_timeout_seconds() -> u64 {
    DEFAULT_CALL_TIMEOUT_SECONDS
}

fn default_queue_limit() -> u32 {
    DEFAULT_QUEUE_LIMIT
}

fn default_queue_timeout_seconds() -> u64 {
    DEFAULT_QUEUE_TIMEOUT_SECONDS
}

fn default_lease_idle_seconds() -> u64 {
    DEFAULT_LEASE_IDLE_SECONDS
}

fn default_start_timeout_seconds() -> u64 {
    DEFAULT_START_TIMEOUT_SECONDS
}

fn default_cancel_grace_seconds() -> u64 {
    DEFAULT_CANCEL_GRACE_SECONDS
}

/// A named set of servers a session gets to see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// Profile name, e.g. `default` or `browser`.
    pub name: String,
    /// Servers in the profile, by name.
    #[serde(default)]
    pub servers: Vec<ServerName>,
}

/// The whole gateway configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfig {
    /// Every known server.
    #[serde(default)]
    pub servers: Vec<ServerSpec>,
    /// Named server sets.
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

/// Name of the implicit profile holding enabled servers available across projects.
pub const ALL_PROFILE: &str = "all";

/// Why an [`McpConfig`] cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// Native OAuth requires an HTTP server without a competing Authorization header.
    #[error("server {0} requires HTTP without a configured Authorization header for OAuth")]
    OAuthTransport(ServerName),
    /// Two servers share a name.
    #[error("server {0} is listed more than once")]
    DuplicateServer(ServerName),
    /// Two profiles share a name, or a profile is called like the implicit one.
    #[error("profile {0:?} is defined more than once or shadows the built-in profile")]
    DuplicateProfile(String),
    /// A profile names servers that do not exist.
    #[error("profile {profile:?} names unknown servers: {}", .servers.join(", "))]
    UnknownServers {
        /// The profile.
        profile: String,
        /// The names that are not servers.
        servers: Vec<String>,
    },
    /// No profile has this name.
    #[error("no profile is called {0:?}")]
    UnknownProfile(String),
}

impl McpConfig {
    /// Checks that names are unique and every profile names existing servers.
    ///
    /// # Errors
    ///
    /// The first [`ConfigError`] found.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut seen = std::collections::BTreeSet::new();
        for spec in &self.servers {
            if spec.oauth
                && !matches!(&spec.transport, Transport::Http { headers, secret_headers, .. }
                if !headers.keys().chain(secret_headers).any(|k| k.eq_ignore_ascii_case("authorization")))
            {
                return Err(ConfigError::OAuthTransport(spec.name.clone()));
            }
            if !seen.insert(&spec.name) {
                return Err(ConfigError::DuplicateServer(spec.name.clone()));
            }
        }
        let mut profiles = std::collections::BTreeSet::new();
        for profile in &self.profiles {
            if profile.name == ALL_PROFILE || !profiles.insert(profile.name.as_str()) {
                return Err(ConfigError::DuplicateProfile(profile.name.clone()));
            }
            let unknown: Vec<String> = profile
                .servers
                .iter()
                .filter(|name| !seen.contains(name))
                .map(ToString::to_string)
                .collect();
            if !unknown.is_empty() {
                return Err(ConfigError::UnknownServers {
                    profile: profile.name.clone(),
                    servers: unknown,
                });
            }
        }
        Ok(())
    }

    /// The enabled servers of a profile, in configuration order. [`ALL_PROFILE`] excludes
    /// servers restricted to named profiles.
    ///
    /// # Errors
    ///
    /// [`ConfigError::UnknownProfile`] if no profile has this name.
    pub fn profile_servers(&self, profile: &str) -> Result<Vec<&ServerSpec>, ConfigError> {
        if profile == ALL_PROFILE {
            return Ok(self
                .servers
                .iter()
                .filter(|spec| spec.enabled && !spec.named_profiles_only)
                .collect());
        }
        let wanted = self
            .profiles
            .iter()
            .find(|candidate| candidate.name == profile)
            .ok_or_else(|| ConfigError::UnknownProfile(profile.to_owned()))?;
        Ok(self
            .servers
            .iter()
            .filter(|spec| spec.enabled && wanted.servers.contains(&spec.name))
            .collect())
    }
}

/// Where a server is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerState {
    /// Not running; the next request that needs it starts it.
    Stopped,
    /// Being started.
    Starting,
    /// Running and answering.
    Running,
    /// Failed recently; waiting before the next attempt.
    Backoff,
    /// Failed and not retried until asked.
    Failed,
}

/// A snapshot of one server for status displays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerStatus {
    /// Server name.
    pub name: ServerName,
    /// Current lifecycle state.
    pub state: ServerState,
    /// Sharing policy.
    pub policy: Policy,
    /// Process id of the child, for a running stdio server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Number of tools in the catalog, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u32>,
    /// Requests being answered right now.
    pub in_flight: u32,
    /// Requests waiting their turn.
    pub queued: u32,
    /// Times the server was started after its first start.
    pub restarts: u32,
    /// The most recent start or request failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// When the server last finished a request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<Timestamp>,
    /// Whether a tool catalog is cached, so listing does not need a running server.
    pub catalog_cached: bool,
    /// Client holding an `exclusive` server right now. Requests without a client id hold it
    /// as [`ANONYMOUS_CLIENT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_holder: Option<String>,
    /// Requests waiting their turn, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue: Vec<QueuedCall>,
    /// When a failing server will be tried again, while in [`ServerState::Backoff`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<Timestamp>,
    /// Calls that reached the gateway for this server since its process last
    /// started (since the gateway started, for a server that never ran),
    /// whatever their outcome. Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<u64>,
    /// How many of [`ServerStatus::calls`] failed: the tool reported an error,
    /// the call timed out, was refused or the server failed. Calls the client
    /// cancelled are not failures. Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors: Option<u64>,
    /// When the last of those failures happened. Only the time: what failed is
    /// in [`ServerStatus::last_error`] and `mcp.calls`. Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_at: Option<Timestamp>,
    /// Memory and processor time of the server's process tree, for a running
    /// stdio server. Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<ResourceTotals>,
}

/// Client id of requests made with the gateway's operator token and no
/// `X-Navak-Session` header. Session credentials always carry their session.
pub const ANONYMOUS_CLIENT: &str = "anonymous";

/// One request waiting in a server's queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedCall {
    /// Client the request comes from.
    pub client: String,
    /// When it started waiting.
    pub since: Timestamp,
}

/// What kind of request a [`CallRecord`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallKind {
    /// `tools/call`.
    Tool,
    /// `resources/read`.
    Resource,
    /// `prompts/get`.
    Prompt,
    /// `completion/complete`.
    Completion,
}

/// How a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOutcome {
    /// Answered normally.
    Ok,
    /// The tool ran and reported a failure (`isError`).
    ToolError,
    /// The call or its wait in the queue took too long.
    Timeout,
    /// The client cancelled or went away.
    Cancelled,
    /// Refused before reaching the server: full queue, failing server.
    Rejected,
    /// The server or the connection to it failed.
    UpstreamFailure,
}

/// One entry of the call log. Holds no arguments and no results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallRecord {
    /// When the request arrived.
    pub at: Timestamp,
    /// Server it was for.
    pub server: ServerName,
    /// Kind of request.
    pub kind: CallKind,
    /// Tool or prompt name. Resource URIs are not recorded: they can carry identifiers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Client id: the Navak session of the request's credential, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// Time spent waiting in the queue or for the server to start, in milliseconds.
    pub queue_ms: u64,
    /// Time from leaving the queue to the answer, in milliseconds.
    pub duration_ms: u64,
    /// How it ended.
    pub outcome: CallOutcome,
    /// Gateway or protocol error text. Never the tool's own output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_name_should_accept_lowercase_digits_dash_and_underscore() {
        assert!(ServerName::new("context7").is_ok());
        assert!(ServerName::new("chrome-devtools_2").is_ok());
        assert!(ServerName::new("a".repeat(MAX_SERVER_NAME_LEN)).is_ok());
    }

    #[test]
    fn server_name_should_reject_path_characters_when_invalid() {
        assert_eq!(ServerName::new(""), Err(ServerNameError::Empty));
        assert_eq!(
            ServerName::new("a".repeat(MAX_SERVER_NAME_LEN + 1)),
            Err(ServerNameError::TooLong)
        );
        assert_eq!(
            ServerName::new("a/b"),
            Err(ServerNameError::InvalidChar('/'))
        );
        assert_eq!(
            ServerName::new("Upper"),
            Err(ServerNameError::InvalidChar('U'))
        );
        assert_eq!(
            ServerName::new("dot.dot"),
            Err(ServerNameError::InvalidChar('.'))
        );
    }

    #[test]
    fn server_name_should_fail_deserialization_when_invalid() {
        let err = serde_json::from_str::<ServerName>("\"../x\"");
        assert!(err.is_err());
    }

    #[test]
    fn server_spec_should_fill_defaults_when_fields_are_missing() {
        let json = r#"{"name":"fs","transport":{"type":"stdio","command":"npx","args":["x"]}}"#;
        let spec: ServerSpec = serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(spec.policy, Policy::Parallel);
        assert!(spec.enabled);
        assert_eq!(spec.idle_stop_seconds, DEFAULT_IDLE_STOP_SECONDS);
        assert_eq!(spec.call_timeout_seconds, DEFAULT_CALL_TIMEOUT_SECONDS);
        assert_eq!(spec.queue_limit, DEFAULT_QUEUE_LIMIT);
        assert_eq!(spec.cancel_grace_seconds, DEFAULT_CANCEL_GRACE_SECONDS);
        let back = serde_json::to_string(&spec).unwrap_or_else(|e| panic!("{e}"));
        let again: ServerSpec = serde_json::from_str(&back).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(spec, again);
    }

    fn spec(name: &str) -> ServerSpec {
        ServerSpec::new(
            ServerName::new(name).unwrap(),
            Transport::Http {
                url: "http://127.0.0.1:1/x/mcp".into(),
                headers: BTreeMap::new(),
                secret_headers: Vec::new(),
            },
        )
    }

    #[test]
    fn validate_should_name_unknown_servers_of_a_profile() {
        let config = McpConfig {
            servers: vec![spec("a")],
            profiles: vec![Profile {
                name: "web".into(),
                servers: vec![
                    ServerName::new("a").unwrap(),
                    ServerName::new("zz").unwrap(),
                    ServerName::new("yy").unwrap(),
                ],
            }],
        };
        let err = config.validate().unwrap_err();
        assert_eq!(
            err.to_string(),
            "profile \"web\" names unknown servers: zz, yy"
        );
    }

    #[test]
    fn validate_should_reject_duplicates_and_shadowing_all() {
        let twice = McpConfig {
            servers: vec![spec("a"), spec("a")],
            profiles: Vec::new(),
        };
        assert!(matches!(
            twice.validate(),
            Err(ConfigError::DuplicateServer(_))
        ));
        let shadow = McpConfig {
            servers: Vec::new(),
            profiles: vec![Profile {
                name: ALL_PROFILE.into(),
                servers: Vec::new(),
            }],
        };
        assert!(matches!(
            shadow.validate(),
            Err(ConfigError::DuplicateProfile(_))
        ));
    }

    #[test]
    fn profile_servers_should_list_enabled_servers_of_the_profile() {
        let mut off = spec("off");
        off.enabled = false;
        let config = McpConfig {
            servers: vec![spec("a"), spec("b"), off],
            profiles: vec![Profile {
                name: "one".into(),
                servers: vec![
                    ServerName::new("b").unwrap(),
                    ServerName::new("off").unwrap(),
                ],
            }],
        };
        let names = |profile: &str| -> Vec<String> {
            config
                .profile_servers(profile)
                .unwrap()
                .iter()
                .map(|spec| spec.name.to_string())
                .collect()
        };
        assert_eq!(names(ALL_PROFILE), ["a", "b"]);
        assert_eq!(names("one"), ["b"]);
        assert!(matches!(
            config.profile_servers("nope"),
            Err(ConfigError::UnknownProfile(_))
        ));
    }

    #[test]
    fn transport_should_use_snake_case_tags() {
        let http = Transport::Http {
            url: "http://127.0.0.1:1/x/mcp".into(),
            headers: BTreeMap::new(),
            secret_headers: vec!["Authorization".into()],
        };
        let json = serde_json::to_value(&http).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(json["type"], "http");
        assert_eq!(json["secret_headers"][0], "Authorization");
        let state = serde_json::to_value(ServerState::Backoff).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(state, "backoff");
    }
}
