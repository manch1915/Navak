//! The local owner's management of durable device grants.

use std::sync::Arc;

mod pairing;
pub(crate) mod push;
pub(crate) mod reads;
mod send;
use pairing::PairingService;
pub(crate) use pairing::{PairingListener, validate_pairing_origin};

use navak_ipc::{DeviceList, DevicePage, DeviceRef, DeviceRevoked, RpcError};
use navak_remote::{
    AuditEntry, AuditLog, DeviceId, GateConfig, RemoteGate, SocketConnections, SystemClock,
    UnknownOutboxRisks,
};
use navak_store::Store;

struct Journal;

impl AuditLog for Journal {
    fn append(&self, entry: AuditEntry) {
        tracing::info!(device = ?entry.device, action = ?entry.action, outcome = ?entry.outcome, "device grant");
    }
}

#[derive(Clone)]
pub(crate) struct Devices {
    store: Store,
    gate: Arc<RemoteGate>,
    connections: Arc<SocketConnections>,
    pairing: PairingService,
    reads: Option<Arc<reads::Source>>,
    outbox: Option<crate::outbox::Outbox>,
    permission_gate: Option<crate::permission_gate::OutboxGate>,
    sender: Option<navak_sessions::SessionManager>,
    pub(crate) theme_peers: Option<crate::theme_peers::ThemePeers>,
    pub(crate) push: Option<push::Push>,
    pub(crate) bound_push: Option<push::Binding>,
}

impl std::fmt::Debug for Devices {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("Devices").finish_non_exhaustive()
    }
}

impl Devices {
    pub(crate) fn new(store: Store, connections: Arc<SocketConnections>) -> Self {
        let gate = RemoteGate::new(
            GateConfig::default(),
            Arc::new(store.clone()),
            Arc::new(Journal),
            Arc::new(SystemClock),
            connections.clone(),
            Arc::new(UnknownOutboxRisks),
        );
        Self {
            store,
            connections,
            gate: Arc::new(gate),
            pairing: PairingService::new(Arc::new(SystemClock)),
            reads: None,
            sender: None,
            outbox: None,
            permission_gate: None,
            theme_peers: None,
            push: None,
            bound_push: None,
        }
    }

    pub(crate) fn with_permission_gate(
        mut self,
        gate: Option<crate::permission_gate::OutboxGate>,
    ) -> Self {
        self.permission_gate = gate;
        self
    }

    pub(crate) fn with_phone_outbox(mut self, outbox: crate::outbox::Outbox) -> Self {
        self.outbox = Some(outbox);
        self
    }

    pub(crate) fn with_theme_peers(mut self, peers: crate::theme_peers::ThemePeers) -> Self {
        self.theme_peers = Some(peers);
        self
    }

    pub(crate) fn with_push(mut self, push: push::Push) -> Self {
        self.push = Some(push);
        self
    }

    pub(crate) fn bind_phone_push(
        &mut self,
        origin: &str,
        stop: &tokio_util::sync::CancellationToken,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let binding = self.push.as_ref()?.bind(origin, stop);
        let idle = self.gate.idle_limit();
        self.bound_push = Some(binding.clone());
        let manager = self.sender.clone()?;
        Some(tokio::spawn(binding.run(manager, idle)))
    }

    /// Authenticate a device against its durable grant on a blocking worker.
    pub(crate) fn authenticate_device(
        &self,
        token: &str,
    ) -> Result<navak_remote::RemoteCaller, navak_remote::AuthError> {
        self.gate.authenticate_proxied(token)
    }

    /// Publish an HTTPS origin only after its listener is bound.
    pub(crate) fn activate_pairing(&self, origin: &str) -> Result<Arc<PairingListener>, RpcError> {
        self.pairing.activate(origin, self.store.clone())
    }

    pub(crate) async fn pairing_call(
        &self,
        call: navak_ipc::Call,
        ctx: navak_ipc::ConnectionContext,
    ) -> Result<navak_ipc::Reply, RpcError> {
        let service = self.pairing.clone();
        tokio::task::spawn_blocking(move || service.owner_call(call, &ctx))
            .await
            .map_err(|_| RpcError::internal("pairing worker failed"))?
    }

    pub(crate) async fn list(&self, query: DeviceList) -> Result<DevicePage, RpcError> {
        let after = query.after.as_deref().map(parse_id).transpose()?;
        self.store
            .call(move |db| db.device_page(after.as_ref()))
            .await
            .map_err(crate::handler::store_error)
    }

    pub(crate) async fn revoke(&self, target: DeviceRef) -> Result<DeviceRevoked, RpcError> {
        let id = parse_id(&target.id)?;
        let gate = self.gate.clone();
        let push = self.push.clone();
        let revoked = tokio::task::spawn_blocking(move || {
            let result = gate.revoke_status(&id)?;
            if result.is_some()
                && let Some(push) = push
            {
                push.revoked(&id);
            }
            Ok::<_, navak_remote::StoreError>(result)
        })
        .await
        .map_err(|_| RpcError::internal("device revocation worker failed"))?
        .map_err(|_| RpcError::internal("could not revoke device"))?;
        Ok(DeviceRevoked {
            revoked: revoked == Some(true),
        })
    }
}

fn parse_id(text: &str) -> Result<DeviceId, RpcError> {
    DeviceId::parse(text).ok_or_else(|| RpcError::bad_request("invalid device identifier"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_remote::{Device, DeviceKey, DeviceStore, Scopes, SocketConnections, TokenHash};
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    fn socket_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        (listener.accept().unwrap().0, peer)
    }

    #[tokio::test]
    async fn local_revocation_closes_an_open_device_and_never_lists_its_credentials() {
        let store = Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap();
        let id = DeviceId::parse(&"4".repeat(32)).unwrap();
        let device = Device {
            id: id.clone(),
            name: "Fixture".into(),
            scopes: Scopes::all(),
            key: DeviceKey::from_bytes(&[3; 32]).unwrap(),
            token_hash: TokenHash::of("fixture"),
            created_at: 100,
            last_seen_at: 100,
            revoked_at: None,
        };
        store.insert(device).unwrap();
        let port = Arc::new(SocketConnections::default());
        let (socket, mut peer) = socket_pair();
        let active = || store.get(&id).unwrap().is_some_and(|d| !d.is_revoked());
        let _registration = port.register(&id, &socket, active).unwrap().unwrap();
        let devices = Devices::new(store.clone(), port.clone());
        let page = devices.list(DeviceList::default()).await.unwrap();
        assert_eq!(
            serde_json::to_value(&page.devices[0]).unwrap(),
            serde_json::json!({
                "id":id.as_str(), "name":"Fixture", "scopes":["read","send","approve"],
                "created_at":100, "last_seen_at":100, "revoked_at":null
            })
        );
        let target = DeviceRef { id: id.to_string() };
        let started = Instant::now();
        assert!(devices.revoke(target.clone()).await.unwrap().revoked);
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
        assert!(started.elapsed() < Duration::from_secs(1));
        let (late, mut late_peer) = socket_pair();
        assert!(port.register(&id, &late, active).unwrap().is_none());
        assert_eq!(late_peer.read(&mut [0; 1]).unwrap(), 0);
        assert!(!devices.revoke(target).await.unwrap().revoked);
        assert!(
            devices.list(DeviceList::default()).await.unwrap().devices[0]
                .revoked_at
                .is_some()
        );
        assert!(
            devices
                .revoke(DeviceRef {
                    id: "invalid".into()
                })
                .await
                .is_err()
        );
        assert!(
            devices
                .list(DeviceList {
                    after: Some("invalid".into())
                })
                .await
                .is_err()
        );
    }
}
