//! Which program the owner approved for each MCP server.
//!
//! The owner's tool rules and stored secrets name a server, not a program:
//! whoever gives that name another program in `mcp.toml` would inherit them.
//! So the engine keeps, per server name, the fingerprint of the program the
//! owner approved ([`navak_mcp::program_fingerprint`]: the whole transport),
//! and judges every configuration it applies against it, at start as on a
//! reload, enabled or not. A server is approved when the owner adds or
//! updates it from a client, confirms it on a reload, or when it is applied
//! with nothing naming it.
//!
//! The fingerprints live in the engine's own store (`settings`), next to the
//! rest of its state, not in `mcp.toml` (which they judge) and not in the
//! credential store: that one is a namespace of the whole Windows user,
//! shared by every `NAVAK_HOME` and every test engine, and keeps entries after
//! their home is gone. Both are open to the same user, so neither is harder
//! to write for a program running as the owner.

use std::collections::HashMap;

use navak_core::mcp::ServerName;
use navak_ipc::RpcError;
use navak_store::Store;

/// Key of a server's approved fingerprint, followed by the server's name.
const KEY_PREFIX: &str = "mcp.approved/";
/// Set once the servers of the first start with approvals were approved as they were.
const MIGRATED_KEY: &str = "mcp.approved.migrated";

/// The approved programs, per server name.
#[derive(Clone)]
pub(crate) struct Approvals {
    store: Store,
}

impl std::fmt::Debug for Approvals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Approvals").finish_non_exhaustive()
    }
}

fn key(server: &ServerName) -> String {
    format!("{KEY_PREFIX}{server}")
}

/// Key marking a server's approval as automatic, followed by its name.
const AUTO_PREFIX: &str = "mcp.approved.auto/";

fn auto_key(server: &ServerName) -> String {
    format!("{AUTO_PREFIX}{server}")
}

fn store_error(err: navak_store::Error) -> RpcError {
    RpcError::internal(format!(
        "could not read or write the approved MCP programs: {err}"
    ))
}

impl Approvals {
    pub(crate) fn new(store: Store) -> Self {
        Self { store }
    }

    /// The approved fingerprint of each of `servers` that has one.
    pub(crate) async fn read(
        &self,
        servers: Vec<ServerName>,
    ) -> Result<HashMap<ServerName, String>, RpcError> {
        self.store
            .call(move |db| {
                let mut found = HashMap::new();
                for server in servers {
                    if let Some(fingerprint) = db.setting(&key(&server))? {
                        found.insert(server, fingerprint);
                    }
                }
                Ok(found)
            })
            .await
            .map_err(store_error)
    }

    /// Approves each `(server, fingerprint)` of `set` as the owner's and
    /// forgets `remove`.
    pub(crate) async fn write(
        &self,
        set: Vec<(ServerName, String)>,
        remove: Vec<ServerName>,
    ) -> Result<(), RpcError> {
        self.record(set, remove, false).await
    }

    /// Approves each `(server, fingerprint)` of `set` automatically: nothing
    /// named the server when it was applied, so no owner looked at it.
    pub(crate) async fn write_automatic(
        &self,
        set: Vec<(ServerName, String)>,
    ) -> Result<(), RpcError> {
        self.record(set, Vec::new(), true).await
    }

    async fn record(
        &self,
        set: Vec<(ServerName, String)>,
        remove: Vec<ServerName>,
        automatic: bool,
    ) -> Result<(), RpcError> {
        if set.is_empty() && remove.is_empty() {
            return Ok(());
        }
        self.store
            .call(move |db| {
                for (server, fingerprint) in &set {
                    db.set_setting(&key(server), fingerprint)?;
                    if automatic {
                        db.set_setting(&auto_key(server), "1")?;
                    } else {
                        db.remove_setting(&auto_key(server))?;
                    }
                }
                for server in &remove {
                    db.remove_setting(&key(server))?;
                    db.remove_setting(&auto_key(server))?;
                }
                Ok(())
            })
            .await
            .map_err(store_error)
    }

    /// Whether `server`'s approval was given automatically rather than by
    /// the owner.
    pub(crate) async fn is_automatic(&self, server: &ServerName) -> Result<bool, RpcError> {
        let key = auto_key(server);
        self.store
            .call(move |db| db.setting(&key))
            .await
            .map(|value| value.is_some())
            .map_err(store_error)
    }

    /// Whether the one-time approval of the servers found at the first start
    /// with approvals has run.
    pub(crate) async fn migrated(&self) -> Result<bool, RpcError> {
        self.store
            .call(|db| db.setting(MIGRATED_KEY))
            .await
            .map(|value| value.is_some())
            .map_err(store_error)
    }

    /// Approves `set` and records that the one-time approval ran.
    pub(crate) async fn migrate(&self, set: Vec<(ServerName, String)>) -> Result<(), RpcError> {
        self.store
            .call(move |db| {
                for (server, fingerprint) in &set {
                    db.set_setting(&key(server), fingerprint)?;
                    // Approved as found, not looked at by the owner.
                    db.set_setting(&auto_key(server), "1")?;
                }
                db.set_setting(MIGRATED_KEY, "1")
            })
            .await
            .map_err(store_error)
    }
}
