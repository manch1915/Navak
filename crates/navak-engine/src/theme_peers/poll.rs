use super::*;
use ThemePeerPhase as Phase;
use navak_remote::{
    theme,
    theme_peer::{COLORS_VERSION, MAX_BYTES, Read, Snapshot, VERSION},
};
use reqwest::{Client, StatusCode};
use std::time::Duration;

/// A request contains no setting. The projection is returned only here, after signature and replay checks.
impl Binding {
    pub(crate) fn publish(&self, read: Read) -> Result<Snapshot, StatusCode> {
        if !matches!(read.v, VERSION | COLORS_VERSION) {
            return Err(StatusCode::UPGRADE_REQUIRED);
        }
        let state = self.service.lock();
        let origin = self.origin(&state).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let link = self.service.link(&read.link).map_err(|err| {
            if err.code == ErrorCode::Unavailable {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::FORBIDDEN
            }
        })?;
        if origin != link.local.origin || !read.verified(&link.peer, &link.local, &link.id) {
            return Err(StatusCode::FORBIDDEN);
        }
        let signer = self
            .service
            .key(&link)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let id = link.id.clone();
        let seq = read.seq;
        if !self
            .service
            .0
            .db
            .call_blocking(move |db| db.accept_theme_read(&id, seq))
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        {
            return Err(StatusCode::CONFLICT);
        }
        if read.v == COLORS_VERSION {
            let (current, colors) = theme::exchange_appearance(
                &self.service.0.file,
                &self.service.0.machine,
                None,
                theme::Colors::default(),
                now(),
            )
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            return signer
                .snapshot_colors(&link.local, &link.peer, &read, current, colors)
                .ok_or(StatusCode::FORBIDDEN);
        }
        let current = theme::exchange(&self.service.0.file, &self.service.0.machine, None, now())
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(signer.snapshot(&link.local, &link.peer, &read, current))
    }

    /// Subscribe before the first scan so establishment or revocation during that scan
    /// produces another wake. A listener used only by a phone owns no TLS client or timer.
    pub(crate) async fn poll(self) {
        self.run(build_client, |_| {}).await;
    }
    #[cfg(test)]
    async fn poll_with(&self, client: Client) {
        self.run(|| Some(client.clone()), |_| {}).await;
    }

    async fn run(
        &self,
        mut make_client: impl FnMut() -> Option<Client>,
        mut parked: impl FnMut(Option<Instant>),
    ) {
        let mut changes = self.service.0.wake.subscribe();
        let mut client = None;
        loop {
            if self.stop.is_cancelled() {
                return;
            }
            let binding = self.clone();
            let work = match tokio::task::spawn_blocking(move || binding.scan()).await {
                Ok(Some(work)) => work,
                Ok(None) => return,
                Err(_) => Work {
                    due: Vec::new(),
                    active: Vec::new(),
                    retry_bank: true,
                },
            };
            if work.active.is_empty() {
                client = None;
            }
            if !work.due.is_empty() && client.is_none() {
                client = make_client();
            }
            for link in work.due {
                if self.stop.is_cancelled() {
                    return;
                }
                if let Some(client) = &client {
                    self.pull(client, link).await;
                } else {
                    self.record(&link.id, Phase::Unavailable).await;
                }
            }
            let binding = self.clone();
            let deadline = tokio::task::spawn_blocking(move || {
                binding.next_wake(&work.active, work.retry_bank)
            })
            .await
            .unwrap_or_else(|_| Some(Instant::now() + RETRY_BANK));
            if deadline.is_none() {
                client = None;
            }
            parked(deadline);
            let timer = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                ()=self.stop.cancelled()=>return,
                changed=changes.changed()=>if changed.is_err(){return;},
                ()=timer=>{},
            }
        }
    }

    fn scan(&self) -> Option<Work> {
        let mut state = self.service.lock();
        self.origin(&state)?;
        if state.pending.as_ref().is_some_and(|p| !p.card.open(now())) {
            state.pending = None;
        }
        let mut retry_bank = self.service.recover_locked(&state).is_err();
        let links = self.service.links().unwrap_or_else(|_| {
            retry_bank = true;
            Vec::new()
        });
        let active = links.iter().map(|link| link.id.clone()).collect();
        let at = Instant::now();
        let due = links
            .into_iter()
            .filter(|link| {
                state
                    .attempts
                    .get(&link.id)
                    .is_none_or(|a| a.phase != Phase::NeedsPairing && a.next <= at)
            })
            .collect();
        Some(Work {
            due,
            active,
            retry_bank,
        })
    }

    fn next_wake(&self, active: &[String], retry_bank: bool) -> Option<Instant> {
        let state = self.service.lock();
        let at = Instant::now();
        let bank = retry_bank.then_some(at + RETRY_BANK);
        let expiry = state
            .pending
            .as_ref()
            .map(|p| at + Duration::from_millis(p.card.expires_at.saturating_sub(now())));
        let peers = active.iter().filter_map(|id| match state.attempts.get(id) {
            Some(a) if a.phase == Phase::NeedsPairing => None,
            Some(a) => Some(a.next),
            // A failed worker or a concurrent revoke should never cause a tight retry loop.
            None => Some(at + RETRY_BANK),
        });
        bank.into_iter().chain(expiry).chain(peers).min()
    }

    fn prepare(&self, id: &str) -> Result<Option<Flight>, Phase> {
        let mut state = self.service.lock();
        let local = self.origin(&state).ok_or(Phase::Unavailable)?;
        if state
            .attempts
            .get(id)
            .is_some_and(|a| a.phase == Phase::NeedsPairing || a.next > Instant::now())
        {
            return Ok(None);
        }
        let link = self.service.link(id).map_err(|_| Phase::Unavailable)?;
        if local != link.local.origin
            || crate::devices::validate_pairing_origin(&link.peer.origin).is_err()
        {
            return Err(Phase::NeedsPairing);
        }
        let key = self.service.key(&link)?;
        let row = id.to_owned();
        let sequence = self
            .service
            .0
            .db
            .call_blocking(move |db| db.issue_theme_read(&row))
            .map_err(|_| Phase::Unavailable)?
            .ok_or(Phase::NeedsPairing)?;
        let request = key.read(&link.local, &link.peer, id, sequence);
        let stop = self.stop.child_token();
        state.flights.insert(id.into(), stop.clone());
        Ok(Some(Flight {
            link,
            request,
            stop,
        }))
    }

    async fn pull(&self, client: &Client, link: Link) {
        let binding = self.clone();
        let id = link.id.clone();
        let prepared = tokio::task::spawn_blocking(move || binding.prepare(&id)).await;
        let flight = match prepared {
            Ok(Ok(Some(f))) => f,
            Ok(Err(phase)) => {
                self.record(&link.id, phase).await;
                return;
            }
            _ => return,
        };
        let result = tokio::select! {
            biased;
            ()=flight.stop.cancelled()=>return,
            result=fetch(client,&flight)=>result,
        };
        let phase = match result {
            Ok(reply) => {
                let binding = self.clone();
                tokio::task::spawn_blocking(move || binding.apply(&flight, reply))
                    .await
                    .unwrap_or(Phase::Unavailable)
            }
            Err(phase) => phase,
        };
        self.record(&link.id, phase).await;
    }

    fn apply(&self, flight: &Flight, reply: Snapshot) -> Phase {
        if !reply.verified(&flight.link.peer, &flight.link.local, &flight.request) {
            return Phase::Unavailable;
        }
        let state = self.service.lock();
        if self.origin(&state) != Some(flight.link.local.origin.as_str())
            || flight.stop.is_cancelled()
        {
            return Phase::Unavailable;
        }
        let id = flight.link.id.clone();
        let sequence = flight.request.seq;
        let Ok(Some(live)) = self
            .service
            .0
            .db
            .call_blocking(move |db| db.theme_reply_link(&id, sequence))
        else {
            return Phase::Unavailable;
        };
        if let Err(phase) = self.service.key(&live) {
            return phase;
        }
        let file = &self.service.0.file;
        let machine = &self.service.0.machine;
        let result = match reply.colors {
            Some(colors) => {
                theme::exchange_appearance(file, machine, reply.current, colors, now()).map(|_| ())
            }
            None => theme::exchange(file, machine, reply.current, now()).map(|_| ()),
        };
        match result {
            Ok(_) => Phase::Connected,
            Err(_) => Phase::Unavailable,
        }
    }
    async fn record(&self, id: &str, phase: Phase) {
        let binding = self.clone();
        let id = id.to_owned();
        let _ = tokio::task::spawn_blocking(move || binding.record_attempt(&id, phase)).await;
    }
    fn record_attempt(&self, id: &str, phase: Phase) {
        let mut state = self.service.lock();
        if self.origin(&state).is_none() {
            return;
        }
        // A revoked link cannot be resurrected by its last network completion.
        state.flights.remove(id);
        if self.service.link(id).is_err() {
            return;
        }
        let connected =
            phase == Phase::Connected || state.attempts.get(id).is_some_and(|a| a.connected);
        let phase = if phase == Phase::Waiting && connected {
            Phase::Unavailable
        } else {
            phase
        };
        let delay = if phase == Phase::Connected {
            30
        } else {
            state
                .attempts
                .get(id)
                .map_or(30, |a| (a.delay * 2).min(300))
        };
        state.attempts.insert(
            id.into(),
            Attempt {
                phase,
                connected,
                delay,
                next: Instant::now() + Duration::from_secs(delay),
            },
        );
    }
}

const RETRY_BANK: Duration = Duration::from_secs(30);
struct Work {
    due: Vec<Link>,
    active: Vec<String>,
    retry_bank: bool,
}
fn build_client() -> Option<Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::builder()
        .retry(reqwest::retry::never())
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(8))
        .build()
        .ok()
}

struct Flight {
    link: Link,
    request: Read,
    stop: CancellationToken,
}
async fn fetch(client: &Client, flight: &Flight) -> Result<Snapshot, Phase> {
    let body = serde_json::to_vec(&flight.request).map_err(|_| Phase::Unavailable)?;
    let url = format!("{}/v1/peer/theme/read", flight.link.peer.origin);
    let mut response = client
        .post(url)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|_| Phase::Unavailable)?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::CONFLICT => return Err(Phase::NeedsPairing),
        StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => return Err(Phase::Waiting),
        StatusCode::NOT_FOUND | StatusCode::UPGRADE_REQUIRED => return Err(Phase::Incompatible),
        _ => return Err(Phase::Unavailable),
    }
    if response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        != Some("application/json")
    {
        return Err(Phase::Unavailable);
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err(Phase::Unavailable);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Phase::Unavailable)? {
        if chunk.len() > MAX_BYTES - bytes.len() {
            return Err(Phase::Unavailable);
        }
        bytes.extend_from_slice(&chunk);
    }
    let snapshot: Snapshot = serde_json::from_slice(&bytes).map_err(|_| Phase::Unavailable)?;
    if snapshot.v != flight.request.v {
        return Err(Phase::Incompatible);
    }
    Ok(snapshot)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
