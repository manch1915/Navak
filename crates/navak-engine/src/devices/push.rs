//! Device-owned Web Push subscriptions. Only the configured listener can change one.
use super::{
    Devices,
    reads::{ReadConnection, ReadError},
};
use navak_remote::{
    DeviceId, Forbidden, Scope,
    push::{ApplicationKey, BrowserKeys, PushEndpoint},
};
use navak_store::Store;
use navak_win::credential::{self, Secret};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

mod delivery;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Status,
    Key,
    Subscribe {
        application_key: String,
        subscription: Subscription,
    },
    Remove {
        fingerprint: Option<String>,
    },
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Subscription {
    endpoint: String,
    keys: Keys,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Keys {
    p256dh: String,
    auth: String,
}

impl Subscription {
    fn fingerprint(&self) -> String {
        use sha2::{Digest as _, Sha256};
        let mut hash = Sha256::new();
        hash.update(self.endpoint.as_bytes());
        hash.update([0]);
        hash.update(self.keys.p256dh.as_bytes());
        hash.update([0]);
        hash.update(self.keys.auth.as_bytes());
        format!("{:x}", hash.finalize())
    }
}

#[derive(Deserialize, Serialize)]
struct Stored {
    origin: String,
    application_key: String,
    subscription: Subscription,
}

/// Returned to the authenticated browser. Subscription secrets never leave the vault.
#[derive(Serialize)]
pub(crate) struct Status {
    enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
}

#[derive(Default)]
struct State {
    listener: Option<(Arc<()>, CancellationToken)>,
    flights: HashMap<String, CancellationToken>,
}

struct Vault {
    prefix: String,
    db: Store,
    state: Mutex<State>,
    changed: watch::Sender<()>,
}

#[derive(Clone)]
pub(crate) struct Push(Arc<Vault>);

impl Push {
    pub(crate) fn new(
        db: Store,
        installation: &navak_remote::MachineId,
        prefix: Option<&str>,
    ) -> Self {
        Self(Arc::new(Vault {
            prefix: format!(
                "{}/web-push/{}/",
                prefix.unwrap_or("Navak").trim_end_matches('/'),
                installation.0
            ),
            db,
            state: Mutex::default(),
            changed: watch::channel(()).0,
        }))
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn prefix(&self) -> String {
        format!("{}device/", self.0.prefix)
    }
    fn target(&self, id: &DeviceId) -> String {
        format!("{}{}", self.prefix(), id.as_str())
    }
    fn key(&self, create: bool) -> Result<ApplicationKey, ReadError> {
        let target = format!("{}vapid", self.0.prefix);
        let bytes = match credential::read(&target).map_err(|_| ReadError::Unavailable)? {
            Some(bytes) => bytes,
            None if create => {
                let key = ApplicationKey::generate().map_err(|_| ReadError::Unavailable)?;
                let bytes = Secret::new(key.as_ref().to_vec());
                credential::write(&target, &bytes).map_err(|_| ReadError::Unavailable)?;
                bytes
            }
            None => return Err(ReadError::Unavailable),
        };
        ApplicationKey::open(bytes.expose()).map_err(|_| ReadError::Unavailable)
    }
    fn subscription(&self, id: &DeviceId) -> Result<Option<Stored>, ReadError> {
        credential::read(&self.target(id))
            .map_err(|_| ReadError::Unavailable)?
            .map(|s| serde_json::from_slice(s.expose()).map_err(|_| ReadError::Unavailable))
            .transpose()
    }
    fn invalidate(&self, state: &mut State, id: &DeviceId) {
        if let Some(flight) = state.flights.remove(id.as_str()) {
            flight.cancel();
        }
        self.0.changed.send_replace(());
    }
    pub(crate) fn revoked(&self, id: &DeviceId) {
        let mut state = self.lock();
        self.invalidate(&mut state, id);
        if credential::delete(&self.target(id)).is_err() {
            tracing::warn!(
                "a revoked push subscription could not be removed from the credential store"
            );
        }
    }
    pub(crate) fn bind(&self, origin: &str, parent: &CancellationToken) -> Binding {
        let epoch = Arc::new(());
        let stop = parent.child_token();
        let mut state = self.lock();
        if let Some((_, old)) = state.listener.replace((epoch.clone(), stop.clone())) {
            old.cancel();
        }
        state.flights.clear();
        Binding {
            push: self.clone(),
            epoch,
            origin: origin.into(),
            stop,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Binding {
    push: Push,
    epoch: Arc<()>,
    origin: String,
    stop: CancellationToken,
}

impl Binding {
    fn current(&self, state: &State) -> bool {
        !self.stop.is_cancelled()
            && state
                .listener
                .as_ref()
                .is_some_and(|(id, _)| Arc::ptr_eq(id, &self.epoch))
    }
    // Forget is authenticated independently of the call quota and read scope. A device
    // must be able to stop its own delivery even after exhausting its ordinary calls.
    pub(crate) fn forget(&self, devices: &Devices, token: &str) -> Result<(), ReadError> {
        let mut state = self.push.lock();
        if !self.current(&state) {
            return Err(ReadError::Unavailable);
        }
        match devices.authenticate_device(token) {
            Ok(caller) => self.remove(&mut state, &caller.device),
            Err(navak_remote::AuthError::Idle | navak_remote::AuthError::Revoked) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn remove(&self, state: &mut State, device: &DeviceId) -> Result<(), ReadError> {
        let removed =
            credential::delete(&self.push.target(device)).map_err(|_| ReadError::Unavailable)?;
        if removed || state.flights.contains_key(device.as_str()) {
            self.push.invalidate(state, device);
        }
        Ok(())
    }

    pub(crate) fn control(
        &self,
        devices: &Devices,
        token: &str,
        body: &[u8],
        socket: &ReadConnection,
    ) -> Result<Status, ReadError> {
        let caller = devices.authenticate_device(token)?;
        devices
            .gate
            .authorize_push_subscription(&caller)
            .map_err(|e| match e {
                Forbidden::RateLimited { retry_at } => ReadError::RateLimited(retry_at),
                _ => ReadError::Forbidden,
            })?;
        devices.register_response(token, &caller, Some(Scope::Read), socket)?;
        let op: Operation = super::reads::params(body)?;
        let mut state = self.push.lock();
        if !self.current(&state) {
            return Err(ReadError::Unavailable);
        }
        devices.check_read(token, &caller.device)?;
        let id = &caller.device;
        let mut result = Status {
            enabled: false,
            key: None,
            fingerprint: None,
        };
        match op {
            Operation::Remove { fingerprint } => {
                if let Some(expected) = fingerprint
                    && let Some(saved) = self.push.subscription(id)?
                    && (saved.origin != self.origin || saved.subscription.fingerprint() != expected)
                {
                    return Err(ReadError::Stale);
                }
                self.remove(&mut state, id)?;
            }
            Operation::Key => {
                result.key = Some(self.push.key(true)?.public_key());
            }
            Operation::Status => {
                if let Some(stored) = self
                    .push
                    .subscription(id)?
                    .filter(|s| s.origin == self.origin)
                    && self.push.key(false)?.public_key() == stored.application_key
                {
                    result.enabled = true;
                    result.fingerprint = Some(stored.subscription.fingerprint());
                }
            }
            Operation::Subscribe {
                application_key,
                subscription,
            } => {
                PushEndpoint::parse(&subscription.endpoint).map_err(|_| ReadError::Invalid)?;
                BrowserKeys::from_subscription(&subscription.keys.p256dh, &subscription.keys.auth)
                    .and_then(|keys| keys.seal_waiting())
                    .map_err(|_| ReadError::Invalid)?;
                if application_key != self.push.key(false)?.public_key() {
                    return Err(ReadError::Stale);
                }
                let stored = Stored {
                    origin: self.origin.clone(),
                    application_key,
                    subscription,
                };
                result.fingerprint = Some(stored.subscription.fingerprint());
                if !self.push.subscription(id)?.is_some_and(|old| {
                    old.origin == stored.origin
                        && old.application_key == stored.application_key
                        && old.subscription == stored.subscription
                }) {
                    let bytes = Secret::new(
                        serde_json::to_vec(&stored).map_err(|_| ReadError::Unavailable)?,
                    );
                    if bytes.len() > credential::MAX_SECRET_LEN {
                        return Err(ReadError::Invalid);
                    }
                    credential::write(&self.push.target(id), &bytes)
                        .map_err(|_| ReadError::Unavailable)?;
                    self.push.invalidate(&mut state, id);
                }
                result.enabled = true;
            }
        }
        Ok(result)
    }
}
