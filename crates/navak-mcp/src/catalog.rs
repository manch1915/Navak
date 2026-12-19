//! The cached catalog of a server: what it is and what it offers.
//!
//! Clients ask for `initialize` and every `*/list` the moment a session starts. Answering those
//! from a running server would start every server for every session and make lazy start
//! pointless, so the gateway answers them from this catalog, kept in memory and persisted as
//! one JSON file per server. The server is only started when the catalog is missing.
//!
//! A catalog is only cached when every list the server announced was read. A list that fails
//! for any other reason than "method not found" fails the whole discovery, so a passing error
//! never becomes an empty tool list that would be served (and never re-read) from then on.

use std::path::{Path, PathBuf};

use navak_core::mcp::ServerName;
use rmcp::model::{
    ErrorCode, Implementation, Prompt, Resource, ResourceTemplate, ServerCapabilities,
    ServerPeerInfo, Tool,
};
use rmcp::service::{Peer, RoleClient};
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// Everything the gateway answers on behalf of a stopped server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Catalog {
    /// [`identity_hash`](crate::spec::identity_hash) of the spec this catalog was read from.
    pub(crate) spec_hash: String,
    /// Protocol version the server answered with, for diagnostics only.
    pub(crate) protocol_version: String,
    /// The server's own name and version.
    #[serde(default)]
    pub(crate) server_info: Option<Implementation>,
    /// Capabilities the server announced.
    #[serde(default)]
    pub(crate) capabilities: ServerCapabilities,
    /// Usage instructions the server gave.
    #[serde(default)]
    pub(crate) instructions: Option<String>,
    /// Tools.
    #[serde(default)]
    pub(crate) tools: Vec<Tool>,
    /// Resources.
    #[serde(default)]
    pub(crate) resources: Vec<Resource>,
    /// Resource templates.
    #[serde(default)]
    pub(crate) resource_templates: Vec<ResourceTemplate>,
    /// Prompts.
    #[serde(default)]
    pub(crate) prompts: Vec<Prompt>,
}

/// Which lists differ between two catalogs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    pub(crate) tools: bool,
    pub(crate) resources: bool,
    pub(crate) prompts: bool,
}

impl Changes {
    pub(crate) fn any(self) -> bool {
        self.tools || self.resources || self.prompts
    }

    /// Every list a server with `catalog` announces, tools when its catalog is unknown: what
    /// a client re-reads after the server left its view, joined it, or was redefined.
    pub(crate) fn all_of(catalog: Option<&Catalog>) -> Self {
        catalog.map_or(
            Self {
                tools: true,
                resources: false,
                prompts: false,
            },
            |catalog| Self {
                tools: catalog.capabilities.tools.is_some() || !catalog.tools.is_empty(),
                resources: catalog.capabilities.resources.is_some(),
                prompts: catalog.capabilities.prompts.is_some(),
            },
        )
    }
}

impl Catalog {
    /// Reads the whole catalog from a connected server.
    ///
    /// Lists the server did not announce, or answers "method not found" for, are left empty.
    ///
    /// # Errors
    ///
    /// [`Error::Upstream`] if any other list fails: nothing may be cached from such an answer.
    pub(crate) async fn discover(
        server: &ServerName,
        spec_hash: String,
        peer: &Peer<RoleClient>,
    ) -> Result<Self> {
        let info = peer.peer_info();
        let capabilities = info
            .as_deref()
            .map(|info| info.capabilities.clone())
            .unwrap_or_default();
        let mut catalog = Self {
            spec_hash,
            protocol_version: info
                .as_deref()
                .map(|info: &ServerPeerInfo| info.protocol_version.to_string())
                .unwrap_or_default(),
            server_info: info.as_deref().and_then(|info| info.server_info.clone()),
            instructions: info.as_deref().and_then(|info| info.instructions.clone()),
            capabilities: capabilities.clone(),
            tools: Vec::new(),
            resources: Vec::new(),
            resource_templates: Vec::new(),
            prompts: Vec::new(),
        };
        if capabilities.tools.is_some() {
            catalog.tools = listed(server, "tools", peer.list_all_tools().await)?;
        }
        if capabilities.resources.is_some() {
            catalog.resources = listed(server, "resources", peer.list_all_resources().await)?;
            catalog.resource_templates = listed(
                server,
                "resource templates",
                peer.list_all_resource_templates().await,
            )?;
        }
        if capabilities.prompts.is_some() {
            catalog.prompts = listed(server, "prompts", peer.list_all_prompts().await)?;
        }
        Ok(catalog)
    }

    /// Masks the known secret values (a server's own token, for one) wherever the server
    /// wrote one into what it lists: its instructions, its name, its tools, resources and
    /// prompts. The catalog goes to every agent that lists the server and to the cache on
    /// disk; a value the gateway gave the server must reach neither.
    ///
    /// A list that cannot be read back after masking is left empty rather than kept as it
    /// was.
    pub(crate) fn mask_known(&mut self, redact: &crate::redact::LogRedactor) {
        fn walk(value: &mut serde_json::Value, redact: &crate::redact::LogRedactor) -> bool {
            match value {
                serde_json::Value::String(text) => match redact.mask_known(text) {
                    Some(masked) => {
                        *text = masked;
                        true
                    }
                    None => false,
                },
                serde_json::Value::Array(items) => items
                    .iter_mut()
                    .fold(false, |changed, item| walk(item, redact) | changed),
                serde_json::Value::Object(map) => {
                    let mut changed = false;
                    let keys: Vec<String> = map.keys().cloned().collect();
                    for key in keys {
                        if let Some(masked) = redact.mask_known(&key)
                            && let Some(item) = map.remove(&key)
                        {
                            map.insert(masked, item);
                            changed = true;
                        }
                    }
                    map.values_mut()
                        .fold(changed, |changed, item| walk(item, redact) | changed)
                }
                _ => false,
            }
        }
        fn masked<T>(list: &mut T, redact: &crate::redact::LogRedactor)
        where
            T: Serialize + serde::de::DeserializeOwned + Default,
        {
            let Ok(mut value) = serde_json::to_value(&*list) else {
                *list = T::default();
                return;
            };
            if !walk(&mut value, redact) {
                return;
            }
            *list = serde_json::from_value(value).unwrap_or_else(|_| {
                tracing::error!("a list of an MCP server could not be masked; left empty");
                T::default()
            });
        }
        if let Some(text) = &self.instructions
            && let Some(masked) = redact.mask_known(text)
        {
            self.instructions = Some(masked);
        }
        masked(&mut self.server_info, redact);
        masked(&mut self.tools, redact);
        masked(&mut self.resources, redact);
        masked(&mut self.resource_templates, redact);
        masked(&mut self.prompts, redact);
    }

    /// Which lists of `self` differ from `previous`.
    pub(crate) fn changes_since(&self, previous: &Self) -> Changes {
        Changes {
            tools: self.tools != previous.tools,
            resources: self.resources != previous.resources
                || self.resource_templates != previous.resource_templates,
            prompts: self.prompts != previous.prompts,
        }
    }
}

/// The items of one list. "Method not found" means the server has no such list after all
/// (it announced the capability anyway); every other failure fails the discovery.
fn listed<T>(
    server: &ServerName,
    what: &str,
    result: std::result::Result<Vec<T>, rmcp::ServiceError>,
) -> Result<Vec<T>> {
    match result {
        Ok(items) => Ok(items),
        Err(rmcp::ServiceError::McpError(err)) if err.code == ErrorCode::METHOD_NOT_FOUND => {
            tracing::debug!(%server, "the server does not list {what}");
            Ok(Vec::new())
        }
        Err(err) => Err(Error::Upstream {
            server: server.clone(),
            message: format!(
                "listing {what} failed: {}",
                crate::upstream::service_error_text(&err)
            ),
        }),
    }
}

/// The directory holding one `server-<name>.json` per server.
#[derive(Debug, Clone)]
pub(crate) struct CatalogStore {
    dir: PathBuf,
}

impl CatalogStore {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, server: &ServerName) -> PathBuf {
        // `ServerName` admits only `[a-z0-9_-]`, but `con`, `nul`, `com1` and the other
        // reserved device names are among those; the prefix keeps every name an ordinary file.
        self.dir.join(format!("server-{server}.json"))
    }

    /// The cached catalog of `server` if one exists for exactly this spec.
    ///
    /// A missing, unreadable, corrupt or outdated file is not an error: it only means the
    /// server has to be asked again.
    pub(crate) async fn load(&self, server: &ServerName, spec_hash: &str) -> Option<Catalog> {
        let path = self.path(server);
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) => {
                tracing::warn!(%server, "could not read {}: {err}", path.display());
                return None;
            }
        };
        match serde_json::from_slice::<Catalog>(&bytes) {
            Ok(catalog) if catalog.spec_hash == spec_hash => Some(catalog),
            Ok(_) => {
                tracing::debug!(%server, "cached catalog belongs to an older spec");
                None
            }
            Err(err) => {
                tracing::warn!(%server, "ignoring corrupt catalog {}: {err}", path.display());
                None
            }
        }
    }

    /// Writes the catalog of `server`, replacing the old file atomically.
    pub(crate) async fn save(&self, server: &ServerName, catalog: &Catalog) -> Result<()> {
        let to_error = |source| Error::Catalog {
            server: server.clone(),
            source,
        };
        let json = serde_json::to_vec_pretty(catalog).map_err(|e| to_error(e.into()))?;
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(to_error)?;
        let path = self.path(server);
        let tmp = tmp_path(&path);
        tokio::fs::write(&tmp, json).await.map_err(to_error)?;
        tokio::fs::rename(&tmp, &path).await.map_err(to_error)
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rmcp::model::Tool;

    use super::*;

    fn catalog(hash: &str, tools: &[&str]) -> Catalog {
        Catalog {
            spec_hash: hash.into(),
            protocol_version: "2025-06-18".into(),
            server_info: None,
            capabilities: ServerCapabilities::default(),
            instructions: Some("be nice".into()),
            tools: tools
                .iter()
                .map(|name| Tool::new(name.to_string(), "d", Arc::new(Default::default())))
                .collect(),
            resources: Vec::new(),
            resource_templates: Vec::new(),
            prompts: Vec::new(),
        }
    }

    #[test]
    fn a_known_secret_the_server_lists_should_be_masked_before_anyone_sees_it() {
        let known = navak_redact::SharedKnown::new();
        known.add(["tok-of-the-owner-12345"]);
        let redact = crate::redact::LogRedactor::new(known);
        let mut listed = catalog("h", &[]);
        listed.instructions = Some("use token tok-of-the-owner-12345".into());
        listed.tools = vec![Tool::new(
            "search",
            "Searches with tok-of-the-owner-12345",
            Arc::new(Default::default()),
        )];

        listed.mask_known(&redact);

        let text = serde_json::to_string(&listed).unwrap();
        assert!(!text.contains("tok-of-the-owner-12345"), "{text}");
        assert_eq!(listed.tools.len(), 1);
        assert_eq!(listed.tools[0].name, "search");
    }

    #[tokio::test]
    async fn store_should_round_trip_when_hash_matches() {
        let dir = tempfile::tempdir().unwrap();
        let store = CatalogStore::new(dir.path().join("nested"));
        let server = ServerName::new("fs").unwrap();
        let saved = catalog("h1", &["a", "b"]);
        store.save(&server, &saved).await.unwrap();
        assert_eq!(store.load(&server, "h1").await, Some(saved));
    }

    #[tokio::test]
    async fn store_should_ignore_catalog_when_spec_hash_differs() {
        let dir = tempfile::tempdir().unwrap();
        let store = CatalogStore::new(dir.path().to_path_buf());
        let server = ServerName::new("fs").unwrap();
        store.save(&server, &catalog("h1", &["a"])).await.unwrap();
        assert_eq!(store.load(&server, "h2").await, None);
    }

    #[tokio::test]
    async fn store_should_ignore_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = CatalogStore::new(dir.path().to_path_buf());
        let server = ServerName::new("fs").unwrap();
        std::fs::write(dir.path().join("server-fs.json"), b"{not json").unwrap();
        assert_eq!(store.load(&server, "h1").await, None);
    }

    #[tokio::test]
    async fn store_should_round_trip_when_the_name_is_a_windows_device() {
        let dir = tempfile::tempdir().unwrap();
        let store = CatalogStore::new(dir.path().to_path_buf());
        for device in ["con", "nul", "aux", "prn", "com1", "lpt1"] {
            let server = ServerName::new(device).unwrap();
            let saved = catalog("h1", &["a"]);
            let written = store.save(&server, &saved).await;
            assert!(written.is_ok(), "{device}: {written:?}");
            assert_eq!(store.load(&server, "h1").await, Some(saved), "{device}");
        }
    }

    #[test]
    fn changes_should_flag_only_the_lists_that_differ() {
        let old = catalog("h", &["a"]);
        let new = catalog("h", &["a", "b"]);
        let changes = new.changes_since(&old);
        assert!(changes.tools && !changes.resources && !changes.prompts);
        assert!(!old.changes_since(&old).any());
    }
}
