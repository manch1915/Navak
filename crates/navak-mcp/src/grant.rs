//! Who may call which server: one credential per agent process, bound to its Navak session
//! and to the servers of its profile.
//!
//! [`Gateway::client_config`](crate::Gateway::client_config) issues a grant: a fresh random
//! token, the client id it stands for and the set of servers it opens. A request with that
//! token reaches only those servers (any other answers 404, like a server that does not
//! exist) and always counts as that client, whatever `X-Navak-Session` it sends. The grant is
//! revoked when the process it was issued for is gone, and every grant dies with the gateway.
//!
//! The instance token given in [`GatewayOptions`](crate::GatewayOptions) stays as the operator
//! credential: it opens every server and takes the client id from `X-Navak-Session`. It is
//! never written to a client file; the engine keeps it in memory, and tests and tools use it.
//!
//! Tokens are compared in constant time against every live grant, without stopping at the
//! first match, so the time an answer takes says nothing about how much of a token was right.

use std::collections::BTreeSet;
use std::future::{Future, poll_fn};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::task::Poll;

use navak_core::mcp::ServerName;
use tokio_util::sync::CancellationToken;

/// Identifies one issued grant, to revoke it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GrantId(u64);

/// Independent engine-local services. A token for an external namesake never opens these routes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalService {
    Artifacts,
    Browser,
}

impl LocalService {
    pub(crate) const ALL: [Self; 2] = [Self::Artifacts, Self::Browser];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Artifacts => "artifacts",
            Self::Browser => "browser",
        }
    }

    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::Artifacts => crate::artifacts::PATH,
            Self::Browser => "/_/browser/mcp",
        }
    }

    pub(crate) fn prefix(self) -> &'static str {
        match self {
            Self::Artifacts => crate::artifacts::FINGERPRINT_PREFIX,
            Self::Browser => "builtin:browser:v1:",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct IssuedServices {
    pub(crate) artifacts: bool,
    pub(crate) browser: bool,
}

#[derive(Debug)]
struct LocalPermission {
    issued: bool,
    epoch: Mutex<Option<ArtifactEpoch>>,
}

impl LocalPermission {
    fn new(issued: bool) -> Self {
        Self {
            issued,
            epoch: Mutex::new(issued.then(ArtifactEpoch::new)),
        }
    }
}

/// What a session credential allows.
#[derive(Debug)]
pub(crate) struct Grant {
    /// The process received the engine-local artifact endpoint at attach.
    artifacts: LocalPermission,
    browser: LocalPermission,
    pub(crate) id: GrantId,
    /// The Navak session the credential belongs to.
    pub(crate) client: String,
    /// The servers it opens now. A grant issued for a profile follows edits of that profile
    /// and of the configuration (see [`Gateway::reload`](crate::Gateway::reload)).
    servers: RwLock<BTreeSet<ServerName>>,
    /// The servers whose address the client was given when the grant was issued: a server
    /// added later cannot reach that client until it starts again with a new configuration.
    pub(crate) known: BTreeSet<ServerName>,
    /// The profile the set comes from; `None` for a fixed set.
    profile: Mutex<Option<String>>,
    pub(crate) revoked: CancellationToken,
    dispatch_lock: Mutex<()>,
}

#[derive(Debug, Clone)]
pub(crate) struct ArtifactEpoch {
    pub(crate) cancelled: CancellationToken,
    // A public nonce, distinct from the credential. Held calls identify this exact grant epoch.
    pub(crate) nonce: uuid::Uuid,
}

impl ArtifactEpoch {
    fn new() -> Self {
        Self {
            cancelled: CancellationToken::new(),
            nonce: uuid::Uuid::new_v4(),
        }
    }
}

impl Grant {
    fn service(&self, service: LocalService) -> &LocalPermission {
        match service {
            LocalService::Artifacts => &self.artifacts,
            LocalService::Browser => &self.browser,
        }
    }
    pub(crate) fn local_epoch(&self, service: LocalService) -> &Mutex<Option<ArtifactEpoch>> {
        &self.service(service).epoch
    }
    pub(crate) fn set_local(&self, service: LocalService, allowed: bool) {
        let permission = self.service(service);
        let mut current = permission
            .epoch
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if allowed && permission.issued && !self.revoked.is_cancelled() {
            current.get_or_insert_with(ArtifactEpoch::new);
        } else if let Some(previous) = current.take() {
            previous.cancelled.cancel();
        }
    }

    /// Whether it opens `server` now.
    pub(crate) fn opens(&self, server: &str) -> bool {
        self.servers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(server)
    }

    /// The profile its set follows.
    pub(crate) fn profile(&self) -> Option<String> {
        self.profile
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Keeps only the servers of `keep` it opens; returns what it opened before.
    pub(crate) fn keep_only(&self, keep: &BTreeSet<ServerName>) -> BTreeSet<ServerName> {
        let mut servers = self.servers.write().unwrap_or_else(PoisonError::into_inner);
        let before = servers.clone();
        servers.retain(|name| keep.contains(name));
        before
    }

    /// Moves it to `profile` (if given) and to `servers`. Returns the servers it opened before.
    pub(crate) fn set(
        &self,
        profile: Option<String>,
        servers: BTreeSet<ServerName>,
    ) -> BTreeSet<ServerName> {
        if let Some(profile) = profile {
            *self.profile.lock().unwrap_or_else(PoisonError::into_inner) = Some(profile);
        }
        std::mem::replace(
            &mut *self.servers.write().unwrap_or_else(PoisonError::into_inner),
            servers,
        )
    }

    fn revoke(&self) {
        let _guard = self
            .dispatch_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.revoked.cancel();
        for local in LocalService::ALL {
            self.set_local(local, false);
        }
    }

    /// Orders revocation against enqueueing the request to the upstream connection.
    pub(crate) async fn dispatch<T>(&self, send: impl Future<Output = T>) -> Option<T> {
        let mut send = std::pin::pin!(send);
        tokio::select! {
            biased;
            () = self.revoked.cancelled() => None,
            result = poll_fn(|cx| {
                let _guard = self.dispatch_lock.lock().unwrap_or_else(PoisonError::into_inner);
                if self.revoked.is_cancelled() {
                    Poll::Ready(None)
                } else {
                    send.as_mut().poll(cx).map(Some)
                }
            }) => result,
        }
    }
}

/// Who sent a request, as established by its bearer token. Put into the request's extensions
/// by the front, read by the proxy.
#[derive(Debug, Clone)]
pub(crate) enum Caller {
    /// The instance token: every server, identity from `X-Navak-Session`.
    Operator,
    /// A session credential.
    Session(Arc<Grant>),
}

impl Caller {
    /// Whether this caller may reach `server`.
    pub(crate) fn may_reach(&self, server: &str) -> bool {
        match self {
            Self::Operator => true,
            Self::Session(grant) => grant.opens(server),
        }
    }
}

/// The operator token and every live grant.
pub(crate) struct Grants {
    operator: String,
    live: Mutex<Vec<(String, Arc<Grant>)>>,
    next: AtomicU64,
}

impl Grants {
    pub(crate) fn new(operator: String) -> Self {
        Self {
            operator,
            live: Mutex::new(Vec::new()),
            next: AtomicU64::new(1),
        }
    }

    #[cfg(test)]
    /// Issues a credential for `client` opening the fixed set `servers`. Returns its token
    /// and id.
    pub(crate) fn issue(&self, client: &str, servers: BTreeSet<ServerName>) -> (String, GrantId) {
        self.issue_for(client, None, servers, IssuedServices::default())
    }

    /// Issues a credential for `client` opening `servers`, the set of `profile` now (`None`:
    /// a fixed set). Returns its token and id.
    pub(crate) fn issue_for(
        &self,
        client: &str,
        profile: Option<String>,
        servers: BTreeSet<ServerName>,
        local: IssuedServices,
    ) -> (String, GrantId) {
        let id = GrantId(self.next.fetch_add(1, Ordering::Relaxed));
        let token = new_token();
        let grant = Arc::new(Grant {
            artifacts: LocalPermission::new(local.artifacts),
            browser: LocalPermission::new(local.browser),
            id,
            client: client.to_owned(),
            known: servers.clone(),
            servers: RwLock::new(servers),
            profile: Mutex::new(profile),
            revoked: CancellationToken::new(),
            dispatch_lock: Mutex::new(()),
        });
        self.lock().push((token.clone(), grant));
        (token, id)
    }

    /// Revokes one credential. Returns the client it belonged to, if it was live.
    pub(crate) fn revoke(&self, id: GrantId) -> Option<String> {
        let mut live = self.lock();
        let index = live.iter().position(|(_, grant)| grant.id == id)?;
        let (_, grant) = live.remove(index);
        grant.revoke();
        Some(grant.client.clone())
    }

    /// Whether any live credential still stands for `client`.
    pub(crate) fn has_client(&self, client: &str) -> bool {
        self.lock().iter().any(|(_, grant)| grant.client == client)
    }

    /// Every live credential.
    pub(crate) fn live(&self) -> Vec<Arc<Grant>> {
        self.lock().iter().map(|(_, grant)| grant.clone()).collect()
    }

    /// Revokes every credential.
    pub(crate) fn revoke_all(&self) {
        for (_, grant) in self.lock().drain(..) {
            grant.revoke();
        }
    }

    /// Who `token` is, or `None` for an unknown token.
    pub(crate) fn authenticate(&self, token: &str) -> Option<Caller> {
        let mut found = None;
        for (candidate, grant) in self.lock().iter() {
            // No early exit: every grant is compared whatever matched before.
            if constant_time_eq(token.as_bytes(), candidate.as_bytes()) {
                found = Some(Caller::Session(grant.clone()));
            }
        }
        let operator = constant_time_eq(token.as_bytes(), self.operator.as_bytes());
        found.or(operator.then_some(Caller::Operator))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(String, Arc<Grant>)>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 244 random bits from the operating system's generator, as 64 hex digits: two v4 UUIDs,
/// whose bits apart from version and variant come from `getrandom`.
fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn servers(names: &[&str]) -> BTreeSet<ServerName> {
        names.iter().map(|n| ServerName::new(*n).unwrap()).collect()
    }

    #[test]
    fn a_grant_should_open_its_servers_only_until_revoked() {
        let grants = Grants::new("operator-token-0123456789".into());
        let (token, id) = grants.issue("s1", servers(&["fs"]));

        let caller = grants.authenticate(&token).unwrap();
        assert!(matches!(&caller, Caller::Session(grant) if grant.client == "s1"));
        assert!(caller.may_reach("fs") && !caller.may_reach("web"));
        assert_eq!(grants.revoke(id).as_deref(), Some("s1"));
        assert!(grants.authenticate(&token).is_none());
        assert!(!grants.has_client("s1"));
    }

    #[test]
    fn artifact_permission_expires_for_queued_requests_and_orders_revocation_against_commit() {
        use crate::ArtifactSession;
        let grants = Grants::new("operator".into());
        let (token, id) = grants.issue_for(
            "session",
            Some("all".into()),
            servers(&["artifacts"]),
            IssuedServices {
                artifacts: true,
                browser: false,
            },
        );
        let caller = grants.authenticate(&token).unwrap();
        let stale = ArtifactSession::from_caller(&caller, LocalService::Artifacts).unwrap();
        let Caller::Session(grant) = &caller else {
            unreachable!()
        };
        grant.set_local(LocalService::Artifacts, false);
        grant.set_local(LocalService::Artifacts, true);
        assert!(stale.write_permit().is_none());
        let live = ArtifactSession::from_caller(&caller, LocalService::Artifacts).unwrap();
        let commit = live.write_permit().unwrap();
        std::thread::scope(|scope| {
            let revoke = scope.spawn(|| grants.revoke(id));
            // Revoke cancels this independent token before it waits on the commit.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !grant.revoked.is_cancelled() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(!revoke.is_finished());
            drop(commit);
            assert_eq!(revoke.join().unwrap().as_deref(), Some("session"));
        });
        assert!(live.write_permit().is_none());
    }

    #[test]
    fn browser_and_artifact_epochs_expire_independently_for_one_process() {
        use crate::ArtifactSession;
        let grants = Grants::new("operator".into());
        let (token, _) = grants.issue_for(
            "first",
            None,
            servers(&["artifacts", "browser"]),
            IssuedServices {
                artifacts: true,
                browser: true,
            },
        );
        let caller = grants.authenticate(&token).unwrap();
        let a = ArtifactSession::from_caller(&caller, LocalService::Artifacts).unwrap();
        let b = ArtifactSession::from_caller(&caller, LocalService::Browser).unwrap();
        assert!(!a.same_epoch(&b) && a.same_live_process(&b));
        let Caller::Session(grant) = &caller else {
            panic!("missing session")
        };
        grant.set_local(LocalService::Browser, false);
        assert!(a.current().is_some() && b.write_permit().is_none() && !a.same_live_process(&b));
        grant.set_local(LocalService::Browser, true);
        let next = ArtifactSession::from_caller(&caller, LocalService::Browser).unwrap();
        assert!(!next.same_epoch(&b) && next.same_live_process(&a));
    }

    #[test]
    fn tokens_should_differ_and_the_operator_should_reach_everything() {
        let grants = Grants::new("operator-token-0123456789".into());
        let (a, _) = grants.issue("s1", servers(&[]));
        let (b, _) = grants.issue("s1", servers(&[]));

        assert!(a != b && a.len() == 64 && a.chars().all(|c| c.is_ascii_hexdigit()));
        let operator = grants.authenticate("operator-token-0123456789").unwrap();
        assert!(matches!(operator, Caller::Operator) && operator.may_reach("anything"));
        assert!(grants.authenticate("wrong").is_none());
    }

    #[test]
    fn constant_time_eq_should_compare_bytes() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
