use super::*;
use navak_core::{model::SessionId, request::RequestId};
use navak_remote::{Clock as _, DeviceStore as _, SystemClock};
use navak_sessions::{ManagerEvent, SessionManager};
use std::time::Duration;
use tokio::sync::broadcast;

#[cfg(test)]
mod tests;

// A vault timestamp can be shared by two rapid writes. Include the actual stored bytes
// so a receipt for one subscription cannot match a different address or key.
type Version = [u8; 32];

fn version_of(bytes: &Secret, written: u64) -> Version {
    use sha2::{Digest as _, Sha256};
    let mut digest = Sha256::new();
    digest.update(written.to_be_bytes());
    digest.update(bytes.expose());
    digest.finalize().into()
}

struct Packet {
    endpoint: PushEndpoint,
    authorization: String,
    body: Vec<u8>,
    version: Version,
    stop: CancellationToken,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Accepted,
    Gone,
    Retry,
    Skipped,
}

trait Transport: Send + Sync {
    fn post(&self, packet: &Packet) -> impl std::future::Future<Output = Delivery> + Send;
}

struct Network(std::sync::OnceLock<reqwest::Client>);
impl Transport for Network {
    async fn post(&self, packet: &Packet) -> Delivery {
        if self.0.get().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let client = reqwest::Client::builder()
                .https_only(true)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(4))
                .timeout(Duration::from_secs(8))
                .build();
            let Ok(client) = client else {
                return Delivery::Retry;
            };
            let _ = self.0.set(client);
        }
        let Some(client) = self.0.get() else {
            return Delivery::Retry;
        };
        let Ok(mut authorization) = reqwest::header::HeaderValue::from_str(&packet.authorization)
        else {
            return Delivery::Skipped;
        };
        authorization.set_sensitive(true);
        let response = client
            .post(packet.endpoint.delivery_url())
            .header("authorization", authorization)
            .header("content-encoding", "aes128gcm")
            .header("content-type", "application/octet-stream")
            .header("ttl", "60")
            .header("topic", "navak-waiting")
            .body(packet.body.clone())
            .send()
            .await;
        match response {
            Ok(r) if r.status().is_success() => Delivery::Accepted,
            Ok(r) if matches!(r.status().as_u16(), 404 | 410) => Delivery::Gone,
            _ => Delivery::Retry,
        }
    }
}

impl Binding {
    fn subscribers(&self, idle: u64) -> Result<Vec<DeviceId>, ReadError> {
        let state = self.push.lock();
        if !self.current(&state) {
            return Ok(Vec::new());
        }
        let prefix = self.push.prefix();
        let names = credential::list(&prefix).map_err(|_| ReadError::Unavailable)?;
        let mut result = Vec::new();
        for id in names
            .into_iter()
            .filter_map(|s| DeviceId::parse(s.strip_prefix(&prefix)?))
        {
            let device = self
                .push
                .0
                .db
                .get(&id)
                .map_err(|_| ReadError::Unavailable)?;
            if device.is_some_and(|d| {
                !d.is_revoked()
                    && !d.is_idle(SystemClock.now(), idle)
                    && d.scopes.contains(Scope::Read)
            }) {
                match self.push.subscription(&id) {
                    Ok(Some(record)) if record.origin == self.origin => result.push(id),
                    // The packet for this one device will retry reading its record.
                    // A damaged or temporarily unavailable entry must not stall other phones.
                    Err(_) => result.push(id),
                    _ => {}
                }
            }
        }
        Ok(result)
    }

    fn packet(
        &self,
        id: &DeviceId,
        session: &SessionId,
        idle_limit: u64,
        sent: Option<Version>,
    ) -> Result<Option<Packet>, ReadError> {
        let mut state = self.push.lock();
        if !self.current(&state) {
            return Ok(None);
        }
        let now = SystemClock.now();
        let db = &self.push.0.db;
        let Some(device) = db.get(id).map_err(|_| ReadError::Unavailable)? else {
            return Ok(None);
        };
        if device.is_revoked()
            || device.is_idle(now, idle_limit)
            || !device.scopes.contains(Scope::Read)
        {
            return Ok(None);
        }
        super::super::reads::visible_session(db, session)?;
        let Some((bytes, written)) = credential::read_versioned(&self.push.target(id))
            .map_err(|_| ReadError::Unavailable)?
        else {
            return Ok(None);
        };
        let version = version_of(&bytes, written);
        if sent == Some(version) {
            return Ok(None);
        }
        let stored: Stored =
            serde_json::from_slice(bytes.expose()).map_err(|_| ReadError::Unavailable)?;
        if stored.origin != self.origin {
            return Ok(None);
        }
        let signer = self.push.key(false)?;
        if stored.application_key != signer.public_key() {
            return Ok(None);
        }
        let sub = stored.subscription;
        let endpoint = PushEndpoint::parse(&sub.endpoint).map_err(|_| ReadError::Unavailable)?;
        let authorization = signer
            .authorization(&endpoint, &self.origin, now / 1000)
            .map_err(|_| ReadError::Unavailable)?;
        let body = BrowserKeys::from_subscription(&sub.keys.p256dh, &sub.keys.auth)
            .and_then(|k| k.seal_waiting())
            .map_err(|_| ReadError::Unavailable)?;
        let stop = self.stop.child_token();
        if let Some(previous) = state.flights.insert(id.as_str().into(), stop.clone()) {
            previous.cancel()
        }
        Ok(Some(Packet {
            endpoint,
            authorization,
            body,
            version,
            stop,
        }))
    }

    fn finish(
        &self,
        id: &DeviceId,
        version: Version,
        stop: &CancellationToken,
        outcome: &Delivery,
    ) -> Result<(), ()> {
        let mut state = self.push.lock();
        if !self.current(&state) || stop.is_cancelled() {
            return Ok(());
        }
        state.flights.remove(id.as_str());
        if *outcome == Delivery::Gone {
            let name = self.push.target(id);
            if credential::read_versioned(&name)
                .map_err(|_| ())?
                .is_some_and(|(bytes, written)| version_of(&bytes, written) == version)
            {
                credential::delete(&name).map_err(|_| ())?;
                self.push.0.changed.send_replace(());
            }
        }
        Ok(())
    }

    async fn send_one(
        &self,
        id: DeviceId,
        session: SessionId,
        idle: u64,
        already: Option<Version>,
        transport: &impl Transport,
        pending: impl FnOnce() -> bool,
    ) -> Result<Option<Version>, ()> {
        let b = self.clone();
        let device = id.clone();
        let packet =
            tokio::task::spawn_blocking(move || b.packet(&device, &session, idle, already))
                .await
                .map_err(|_| ())?;
        let packet = match packet {
            Ok(Some(p)) => p,
            Ok(None) | Err(ReadError::Missing) => return Ok(None),
            Err(_) => return Err(()),
        };
        let outcome = if pending() {
            tokio::select! {biased;
                ()=packet.stop.cancelled()=>return Ok(None),
                result=transport.post(&packet)=>result,
            }
        } else {
            Delivery::Skipped
        };
        let retry = outcome == Delivery::Retry;
        let version = packet.version;
        let accepted = (outcome == Delivery::Accepted).then_some(version);
        let b = self.clone();
        tokio::task::spawn_blocking(move || b.finish(&id, version, &packet.stop, &outcome))
            .await
            .map_err(|_| ())??;
        if retry { Err(()) } else { Ok(accepted) }
    }

    /// No timer, socket or session event subscription is needed without opted-in devices.
    pub(crate) async fn run(self, manager: SessionManager, idle: u64) {
        let mut changed = self.push.0.changed.subscribe();
        let network = Network(std::sync::OnceLock::new());
        let mut sent: HashMap<String, HashMap<RequestId, Version>> = HashMap::new();
        let mut next_attempt: HashMap<String, tokio::time::Instant> = HashMap::new();
        loop {
            if self.stop.is_cancelled() {
                return;
            }
            let b = self.clone();
            let roster = tokio::task::spawn_blocking(move || b.subscribers(idle)).await;
            let ids = match roster {
                Ok(Ok(ids)) => ids,
                _ => {
                    tokio::select! {biased; ()=self.stop.cancelled()=>return,_=changed.changed()=>{},()=tokio::time::sleep(Duration::from_secs(60))=>{}}
                    continue;
                }
            };
            sent.retain(|id, _| ids.iter().any(|d| d.as_str() == id));
            next_attempt.retain(|id, _| ids.iter().any(|d| d.as_str() == id));
            if ids.is_empty() {
                tokio::select! {biased; ()=self.stop.cancelled()=>return,_=changed.changed()=>{}}
                continue;
            }
            let mut events = manager.subscribe();
            loop {
                let keys = manager.waiting_request_ids();
                let pending: std::collections::HashSet<_> =
                    keys.iter().map(|(_, request)| request).collect();
                for seen in sent.values_mut() {
                    seen.retain(|r, _| pending.contains(r));
                }
                let db = self.push.0.db.clone();
                let target = tokio::task::spawn_blocking(move || {
                    for (session, request) in keys {
                        match super::super::reads::visible_session(&db, &session) {
                            Ok(_) => return Ok(Some((session, request))),
                            Err(ReadError::Missing) => continue,
                            Err(err) => return Err(err),
                        }
                    }
                    Ok(None)
                })
                .await;
                let mut retry = None::<tokio::time::Instant>;
                let target = match target {
                    Ok(Ok(target)) => target,
                    _ => {
                        retry = Some(tokio::time::Instant::now() + Duration::from_secs(60));
                        None
                    }
                };
                if let Some((session, request)) = target {
                    for id in &ids {
                        if self.stop.is_cancelled() {
                            return;
                        }
                        let already = sent
                            .get(id.as_str())
                            .and_then(|seen| seen.get(&request))
                            .copied();
                        if let Some(&at) = next_attempt.get(id.as_str())
                            && at > tokio::time::Instant::now()
                        {
                            retry = Some(retry.map_or(at, |other| other.min(at)));
                            continue;
                        }
                        match self
                            .send_one(id.clone(), session.clone(), idle, already, &network, || {
                                manager.request_is_pending(&session, &request)
                            })
                            .await
                        {
                            Ok(Some(version)) => {
                                sent.entry(id.as_str().into())
                                    .or_default()
                                    .insert(request.clone(), version);
                                next_attempt.insert(
                                    id.as_str().into(),
                                    tokio::time::Instant::now() + Duration::from_secs(15),
                                );
                            }
                            Ok(None) => {}
                            Err(()) => {
                                let at = tokio::time::Instant::now() + Duration::from_secs(60);
                                next_attempt.insert(id.as_str().into(), at);
                                retry = Some(retry.map_or(at, |other| other.min(at)));
                            }
                        }
                    }
                }
                tokio::select! {biased;
                    ()=self.stop.cancelled()=>return,
                    _=changed.changed()=>break,
                    alive=attention_change(&mut events)=>if !alive{return},
                    ()=async {if let Some(at)=retry{tokio::time::sleep_until(at).await}else{std::future::pending::<()>().await}}=>{},
                }
            }
        }
    }
}

async fn attention_change(events: &mut broadcast::Receiver<ManagerEvent>) -> bool {
    loop {
        match events.recv().await {
            Ok(
                ManagerEvent::RequestOpened(_)
                | ManagerEvent::RequestClosed { .. }
                | ManagerEvent::SessionUpdated(_)
                | ManagerEvent::SessionDeleted(_),
            )
            | Err(broadcast::error::RecvError::Lagged(_)) => return true,
            Err(broadcast::error::RecvError::Closed) => return false,
            _ => {}
        }
    }
}
