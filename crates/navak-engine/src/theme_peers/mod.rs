//! Mutual consent and signed, read-only theme pulls between two desktop installations.

mod owner;
mod poll;

use navak_ipc::{ErrorCode, RpcError, ThemePeerPhase, ThemePeerPreview};
use navak_remote::{
    Clock as _, MachineId, SystemClock,
    theme_peer::{Card, Signer},
};
use navak_store::{Store, theme_peers::Link};
use navak_win::credential::{self, Secret};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

struct Pending {
    card: Card,
    key: Arc<Secret>,
    preview: Option<(u64, String)>,
}
struct Attempt {
    phase: ThemePeerPhase,
    connected: bool,
    delay: u64,
    next: Instant,
}
#[derive(Default)]
struct State {
    bound: Option<(Arc<()>, String)>,
    pending: Option<Pending>,
    attempts: HashMap<String, Attempt>,
    flights: HashMap<String, CancellationToken>,
}
struct Inner {
    db: Store,
    machine: MachineId,
    file: PathBuf,
    prefix: String,
    state: Mutex<State>,
    wake: watch::Sender<()>,
}
#[derive(Clone)]
pub(crate) struct ThemePeers(Arc<Inner>);
impl std::fmt::Debug for ThemePeers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThemePeers").finish_non_exhaustive()
    }
}
/// All operations on a retired listener must fail, even if its replacement uses the same origin.
#[derive(Clone)]
pub(crate) struct Binding {
    service: ThemePeers,
    epoch: Arc<()>,
    stop: CancellationToken,
}

fn unavailable() -> RpcError {
    RpcError::new(ErrorCode::Unavailable, "theme peer service unavailable")
}
fn conflict() -> RpcError {
    RpcError::conflict("theme peer approval changed or expired")
}
fn now() -> u64 {
    SystemClock.now()
}
fn preview(link: &Link) -> ThemePeerPreview {
    ThemePeerPreview {
        colors: link.local.v == navak_remote::theme_peer::COLORS_VERSION,
        link: link.id.clone(),
        installation: link.peer.installation.clone(),
        origin: link.peer.origin.clone(),
    }
}
impl ThemePeers {
    pub(crate) fn new(
        db: Store,
        machine: MachineId,
        file: PathBuf,
        secret_prefix: Option<&str>,
    ) -> Self {
        let prefix = format!(
            "{}/theme-peer/{}/",
            secret_prefix.unwrap_or("Navak").trim_end_matches('/'),
            machine.0
        );
        Self(Arc::new(Inner {
            db,
            machine,
            file,
            prefix,
            state: Mutex::default(),
            wake: watch::channel(()).0,
        }))
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn target(&self, link: &str) -> String {
        format!("{}{link}", self.0.prefix)
    }
    fn key(&self, link: &Link) -> Result<Signer, ThemePeerPhase> {
        let key = credential::read(&self.target(&link.id))
            .map_err(|_| ThemePeerPhase::Unavailable)?
            .ok_or(ThemePeerPhase::NeedsPairing)?;
        Signer::from_pkcs8(key.expose())
            .filter(|key| key.public() == link.local.key)
            .ok_or(ThemePeerPhase::NeedsPairing)
    }
    fn clean_key(&self, id: &str) -> Result<(), RpcError> {
        let target = self.target(id);
        let id = id.to_owned();
        self.0
            .db
            .call_blocking(move |db| {
                db.clean_theme_key(&id, || {
                    credential::delete(&target)
                        .map(|_| ())
                        .map_err(|_| navak_store::Error::ThemePeerCredential)
                })
            })
            .map(|_| ())
            .map_err(|_| unavailable())
    }
    fn recover(&self) -> Result<(), RpcError> {
        let state = self.lock();
        self.recover_locked(&state)
    }
    fn recover_locked(&self, _state: &State) -> Result<(), RpcError> {
        let ids = self
            .0
            .db
            .call_blocking(|db| db.pending_theme_keys())
            .map_err(|_| unavailable())?;
        let mut result = Ok(());
        for id in ids {
            if let Err(error) = self.clean_key(&id) {
                result = Err(error);
            }
        }
        result
    }
    pub(crate) async fn recover_keys(&self) {
        let service = self.clone();
        if !matches!(
            tokio::task::spawn_blocking(move || service.recover()).await,
            Ok(Ok(()))
        ) {
            tracing::warn!("theme peer credential cleanup remains pending");
        }
    }
    fn link(&self, id: &str) -> Result<Link, RpcError> {
        let id = id.to_owned();
        self.0
            .db
            .call_blocking(move |db| db.theme_peer(&id))
            .map_err(|_| unavailable())?
            .ok_or_else(conflict)
    }
    fn links(&self) -> Result<Vec<Link>, RpcError> {
        self.0
            .db
            .call_blocking(|db| db.theme_peers())
            .map_err(|_| unavailable())
    }
    pub(crate) fn bind(&self, origin: &str, stop: CancellationToken) -> Binding {
        let epoch = Arc::new(());
        let mut state = self.lock();
        state.pending = None;
        state.attempts.clear();
        for (_, flight) in state.flights.drain() {
            flight.cancel();
        }
        state.bound = Some((epoch.clone(), origin.into()));
        self.0.wake.send_replace(());
        Binding {
            service: self.clone(),
            epoch,
            stop,
        }
    }
}
impl Binding {
    fn origin<'a>(&self, state: &'a State) -> Option<&'a str> {
        let (epoch, origin) = state.bound.as_ref()?;
        (!self.stop.is_cancelled() && Arc::ptr_eq(epoch, &self.epoch)).then_some(origin)
    }
    pub(crate) fn close(&self) {
        self.stop.cancel();
        let mut state = self.service.lock();
        if state
            .bound
            .as_ref()
            .is_some_and(|(epoch, _)| Arc::ptr_eq(epoch, &self.epoch))
        {
            state.pending = None;
            state.bound = None;
            state.attempts.clear();
            for (_, flight) in state.flights.drain() {
                flight.cancel();
            }
        }
        self.service.0.wake.send_replace(());
    }
}
