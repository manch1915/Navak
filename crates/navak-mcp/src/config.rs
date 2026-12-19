//! `mcp.toml`: the gateway configuration on disk, and the per-session client configuration.

use std::fmt;
use std::path::{Path, PathBuf};

use navak_core::mcp::McpConfig;
use serde_json::{Value, json};

use crate::grant::GrantId;
use crate::{Error, Result};

/// Reads the configuration. A missing file is an empty configuration; unknown keys are
/// ignored so an older gateway can read a newer file.
///
/// # Errors
///
/// [`Error::File`] if the file cannot be read, [`Error::Parse`] if it is not valid TOML of
/// the expected shape, [`Error::Config`] if it is inconsistent (see [`McpConfig::validate`]).
pub fn load_config(path: &Path) -> Result<McpConfig> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(McpConfig::default()),
        Err(source) => {
            return Err(Error::File {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let config = parse_config(&text).map_err(|message| Error::Parse {
        path: path.to_path_buf(),
        message,
    })?;
    config.validate()?;
    Ok(config)
}

/// Parses `mcp.toml` text without validating it.
///
/// # Errors
///
/// A safe diagnostic with the location of the parse error when available.
pub fn parse_config(text: &str) -> std::result::Result<McpConfig, String> {
    toml::from_str(text).map_err(|err| {
        // The parser's Display includes the input line, which can carry credentials.
        let Some(prefix) = err.span().and_then(|span| text.get(..span.start)) else {
            return "invalid MCP configuration".to_owned();
        };
        let line = prefix.bytes().filter(|&byte| byte == b'\n').count() + 1;
        let column = prefix
            .rsplit_once('\n')
            .map_or(prefix, |(_, tail)| tail)
            .chars()
            .count()
            + 1;
        format!("invalid MCP configuration at line {line}, column {column}")
    })
}

/// Writes the configuration atomically: a temporary file next to it, then a rename, so a
/// crash never leaves half a file.
///
/// # Errors
///
/// [`Error::Config`] if the configuration is inconsistent, [`Error::Parse`] if it cannot be
/// serialized, [`Error::File`] if writing fails.
pub fn save_config(path: &Path, config: &McpConfig) -> Result<()> {
    config.validate()?;
    let text = toml::to_string_pretty(config).map_err(|err| Error::Parse {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;
    let file_error = |source| Error::File {
        path: path.to_path_buf(),
        source,
    };
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(file_error)?;
    }
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp: PathBuf = path.with_file_name(tmp_name);
    std::fs::write(&tmp, text).map_err(file_error)?;
    std::fs::rename(&tmp, path).map_err(file_error)
}

/// The `--mcp-config` object for one agent session, as produced by
/// [`Gateway::client_config`](crate::Gateway::client_config).
///
/// It carries a credential of its own, valid for exactly these servers and this session until
/// [`Gateway::detach`](crate::Gateway::detach), so its `Debug` output is redacted; get the
/// JSON with [`ClientMcpConfig::expose_json`] only to hand it to the agent.
pub struct ClientMcpConfig {
    json: Value,
    servers: Vec<(String, String)>,
    token: String,
    grant: GrantId,
    local_artifact: Option<String>,
    local_browser: Option<String>,
}

impl ClientMcpConfig {
    pub(crate) fn build<'a>(
        servers: impl IntoIterator<Item = (&'a str, String)>,
        token: &str,
        grant: GrantId,
        local_artifact: Option<&str>,
        local_browser: Option<&str>,
    ) -> Self {
        let mut map = serde_json::Map::new();
        let mut listed = Vec::new();
        for (name, url) in servers {
            listed.push((name.to_owned(), url.clone()));
            map.insert(
                name.to_owned(),
                json!({
                    "type": "http",
                    "url": url,
                    "headers": {
                        "Authorization": format!("Bearer {token}"),
                    },
                }),
            );
        }
        Self {
            json: json!({ "mcpServers": map }),
            servers: listed,
            token: token.to_owned(),
            grant,
            local_artifact: local_artifact.map(str::to_owned),
            local_browser: local_browser.map(str::to_owned),
        }
    }

    /// The local endpoint explicitly added when this credential was issued.
    pub fn local_artifact_name(&self) -> Option<&str> {
        self.local_artifact.as_deref()
    }

    /// The independently issued local browser endpoint, if attached to this process.
    pub fn local_browser_name(&self) -> Option<&str> {
        self.local_browser.as_deref()
    }

    /// The JSON object, token included.
    pub fn expose_json(&self) -> &Value {
        &self.json
    }

    /// Consumes the private agent configuration when constructing its per-process file.
    pub fn into_json(self) -> Value {
        self.json
    }

    /// Every server in it with its gateway URL, in the order given; for
    /// agents that take servers one by one rather than as this JSON object.
    pub fn servers(&self) -> &[(String, String)] {
        &self.servers
    }

    /// The bearer token every server in it expects. Hand it to the agent
    /// only where other processes of the machine cannot read it (the
    /// environment of the agent's process, never its command line).
    pub fn expose_token(&self) -> &str {
        &self.token
    }

    /// The credential in it, to revoke with [`Gateway::detach`](crate::Gateway::detach).
    pub fn grant(&self) -> GrantId {
        self.grant
    }

    /// Names of the servers in it.
    pub fn server_names(&self) -> Vec<String> {
        self.json["mcpServers"]
            .as_object()
            .map(|servers| servers.keys().cloned().collect())
            .unwrap_or_default()
    }
}

impl fmt::Debug for ClientMcpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientMcpConfig")
            .field("servers", &self.server_names())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use navak_core::mcp::{Policy, Profile, ServerName, ServerSpec, Transport};

    use super::*;

    fn sample() -> McpConfig {
        let mut env = BTreeMap::new();
        env.insert("MODE".to_owned(), "fast".to_owned());
        let mut browser = ServerSpec::new(
            ServerName::new("browser").unwrap(),
            Transport::Stdio {
                command: "npx".into(),
                args: vec!["-y".into(), "some-browser-mcp".into()],
                cwd: None,
                env,
                secret_env: vec!["API_KEY".into()],
            },
        );
        browser.policy = Policy::Exclusive;
        let docs = ServerSpec::new(
            ServerName::new("docs").unwrap(),
            Transport::Http {
                url: "https://example.test/mcp".into(),
                headers: BTreeMap::new(),
                secret_headers: vec!["Authorization".into()],
            },
        );
        McpConfig {
            servers: vec![browser, docs],
            profiles: vec![Profile {
                name: "web".into(),
                servers: vec![ServerName::new("browser").unwrap()],
            }],
        }
    }

    #[test]
    fn config_should_round_trip_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("mcp.toml");
        save_config(&path, &sample()).unwrap();
        assert_eq!(load_config(&path).unwrap(), sample());
        assert!(!dir.path().join("sub").join("mcp.toml.tmp").exists());
    }

    #[test]
    fn missing_file_should_be_an_empty_config() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_config(&dir.path().join("none.toml")).unwrap(),
            McpConfig::default()
        );
    }

    #[test]
    fn unknown_keys_should_be_ignored() {
        let text = r#"
            future_setting = 1
            [[servers]]
            name = "fs"
            also_new = "x"
            [servers.transport]
            type = "stdio"
            command = "fs-mcp"
        "#;
        let config = parse_config(text).unwrap();
        assert_eq!(config.servers[0].name.as_str(), "fs");
        assert_eq!(config.servers[0].policy, Policy::Parallel);
    }

    #[test]
    fn profile_with_unknown_server_should_fail_to_load_with_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.toml");
        std::fs::write(
            &path,
            "[[profiles]]\nname = \"web\"\nservers = [\"ghost\"]\n",
        )
        .unwrap();
        let err = load_config(&path).unwrap_err().to_string();
        assert!(err.contains("ghost"), "{err}");
    }

    #[test]
    fn client_config_debug_should_hide_the_token() {
        let grants = crate::grant::Grants::new("operator-token-0123456789".into());
        let (_, grant) = grants.issue("session-7", std::collections::BTreeSet::new());
        let config = ClientMcpConfig::build(
            [("fs", "http://127.0.0.1:1/fs/mcp".to_owned())],
            "secret-token-value",
            grant,
            None,
            None,
        );
        let debug = format!("{config:?}");
        assert!(!debug.contains("secret-token-value"), "{debug}");
        assert!(debug.contains("fs"));
        let json = config.expose_json();
        assert_eq!(json["mcpServers"]["fs"]["type"], "http");
        assert_eq!(
            json["mcpServers"]["fs"]["headers"]["Authorization"],
            "Bearer secret-token-value"
        );
        // The credential carries the identity; there is no header to forge.
        assert!(json["mcpServers"]["fs"]["headers"]["X-Navak-Session"].is_null());
        assert_eq!(config.grant(), grant);
        assert_eq!(
            (config.servers(), config.expose_token()),
            (
                &[("fs".to_owned(), "http://127.0.0.1:1/fs/mcp".to_owned())][..],
                "secret-token-value"
            )
        );
    }
}
