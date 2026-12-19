use super::*;
use navak_ipc::{
    ConnectionContext, ThemePeerInfo, ThemePeerOffer, ThemePeerRequest as Request, ThemePeerState,
};
use navak_remote::theme_peer::{self, COLORS_VERSION, MAX_BYTES, OFFER_TTL, VERSION, link_id};

/// The final SQLite commit runs inside the actual desktop registration lease.
pub(super) trait Decision: Clone + Send + 'static {
    fn supports_colors(&self) -> bool {
        false
    }
    fn desktop_pid(&self) -> Option<u32>;
    fn connection_id(&self) -> u64;
    fn if_registered_desktop<T>(&self, pid: u32, commit: impl FnOnce() -> T) -> Option<T>;
}
impl Decision for ConnectionContext {
    fn supports_colors(&self) -> bool {
        self.protocol_minor() >= navak_ipc::protocol::theme_peer::COLORS_SINCE_MINOR
    }
    fn connection_id(&self) -> u64 {
        self.id().0
    }
    fn desktop_pid(&self) -> Option<u32> {
        ConnectionContext::desktop_pid(self)
    }
    fn if_registered_desktop<T>(&self, pid: u32, commit: impl FnOnce() -> T) -> Option<T> {
        ConnectionContext::if_registered_desktop(self, pid, commit)
    }
}

fn forbidden() -> RpcError {
    navak_ipc::roles::forbidden("sync.theme_peer")
}
impl ThemePeers {
    pub(crate) async fn owner(
        &self,
        request: Request,
        ctx: ConnectionContext,
    ) -> Result<ThemePeerState, RpcError> {
        let service = self.clone();
        tokio::task::spawn_blocking(move || service.decide(request, ctx))
            .await
            .map_err(|_| unavailable())?
    }
    pub(super) fn decide(
        &self,
        request: Request,
        ctx: impl Decision,
    ) -> Result<ThemePeerState, RpcError> {
        let changes_schedule = !matches!(&request, Request::Status | Request::Preview { .. });
        let result = self.decide_owner(request, ctx);
        // Failed preparation can also leave a durable key-cleanup record to retry.
        if changes_schedule {
            self.0.wake.send_replace(());
        }
        result
    }
    fn decide_owner(
        &self,
        request: Request,
        ctx: impl Decision,
    ) -> Result<ThemePeerState, RpcError> {
        let pid = ctx.desktop_pid().ok_or_else(forbidden)?;
        if ctx.if_registered_desktop(pid, || ()).is_none() {
            return Err(forbidden());
        }
        let mut state = self.lock();
        let time = now();
        if state.pending.as_ref().is_some_and(|p| !p.card.open(time)) {
            state.pending = None;
        }
        let supports_colors = ctx.supports_colors();
        let new_offer = matches!(&request, Request::OfferColors { .. });
        let requires_color_consent = new_offer
            || state
                .pending
                .as_ref()
                .is_some_and(|p| p.card.v == COLORS_VERSION)
                && matches!(
                    &request,
                    Request::Preview { .. } | Request::Confirm { .. } | Request::Cancel { .. }
                );
        if requires_color_consent && !supports_colors {
            return Err(RpcError::new(
                ErrorCode::UnsupportedVersion,
                "colour sharing requires desktop protocol 1.66",
            ));
        }
        let mut comparison = None;
        match request {
            Request::Status => {}
            Request::Offer { origin } | Request::OfferColors { origin } => {
                let version = if new_offer { COLORS_VERSION } else { VERSION };
                if state.pending.as_ref().is_some_and(|p| p.card.v != version) {
                    return Err(conflict());
                }
                let (_, bound) = state.bound.as_ref().ok_or_else(unavailable)?;
                if &origin != bound {
                    return Err(conflict());
                }
                if state.pending.is_none() {
                    let key = Arc::new(Secret::new(theme_peer::new_key().ok_or_else(unavailable)?));
                    let public = Signer::from_pkcs8(key.expose())
                        .ok_or_else(unavailable)?
                        .public();
                    let card = Card {
                        v: version,
                        installation: self.0.machine.0.clone(),
                        origin,
                        key: public,
                        expires_at: time.saturating_add(OFFER_TTL),
                    };
                    ctx.if_registered_desktop(pid, || {
                        state.pending = Some(Pending {
                            card,
                            key,
                            preview: None,
                        })
                    })
                    .ok_or_else(forbidden)?;
                }
            }
            Request::Preview { offer, card } => {
                let pending = state
                    .pending
                    .as_mut()
                    .filter(|p| p.card.key == offer)
                    .ok_or_else(conflict)?;
                let link = candidate(pending, &card, time)?;
                if self
                    .links()?
                    .iter()
                    .any(|l| l.peer.installation == link.peer.installation)
                {
                    return Err(conflict());
                }
                ctx.if_registered_desktop(pid, || {
                    pending.preview = Some((ctx.connection_id(), link.id.clone()))
                })
                .ok_or_else(forbidden)?;
                comparison = Some(preview(&link));
            }
            Request::Confirm { offer, card, link } => {
                let pending = state
                    .pending
                    .as_ref()
                    .filter(|p| p.card.key == offer)
                    .ok_or_else(conflict)?;
                let candidate = candidate(pending, &card, time)?;
                if candidate.id != link
                    || pending.preview.as_ref() != Some(&(ctx.connection_id(), link.clone()))
                {
                    return Err(conflict());
                }
                if self
                    .links()?
                    .iter()
                    .any(|l| l.peer.installation == candidate.peer.installation)
                {
                    return Err(conflict());
                }
                let deadline = candidate.local.expires_at.min(candidate.peer.expires_at);
                let target = self.target(&link);
                let key = Arc::clone(&pending.key);
                self.clean_key(&link)?;
                let auth = ctx.clone();
                let saved = self.0.db.call_blocking(move |db| {
                    if !db.prepare_theme_key(&candidate.id)? {
                        return Ok(false);
                    }
                    db.approve_theme_peer(&candidate, |tx| {
                        credential::write(&target, &key)
                            .map_err(|_| navak_store::Error::ThemePeerCredential)?;
                        Ok(auth
                            .if_registered_desktop(pid, || (now() < deadline).then(|| tx.commit()))
                            .flatten()
                            .transpose()?
                            .is_some())
                    })
                });
                if !matches!(saved, Ok(true)) {
                    // The prepared name survives until compensation succeeds, including after a crash.
                    if self.clean_key(&link).is_err() {
                        tracing::warn!("theme peer key cleanup remains pending");
                    }
                    if ctx.if_registered_desktop(pid, || ()).is_none() {
                        return Err(forbidden());
                    }
                    return Err(if saved.is_err() {
                        unavailable()
                    } else {
                        conflict()
                    });
                }
                state.pending = None;
            }
            Request::Cancel { offer } => {
                if !state.pending.as_ref().is_some_and(|p| p.card.key == offer) {
                    return Err(conflict());
                }
                ctx.if_registered_desktop(pid, || state.pending = None)
                    .ok_or_else(forbidden)?;
            }
            Request::Revoke { link } => {
                let id = link.clone();
                let auth = ctx.clone();
                if !self
                    .0
                    .db
                    .call_blocking(move |db| {
                        db.revoke_theme_peer(&id, |tx| {
                            Ok(auth
                                .if_registered_desktop(pid, || tx.commit())
                                .transpose()?
                                .is_some())
                        })
                    })
                    .map_err(|_| unavailable())?
                {
                    return Err(conflict());
                }
                state.attempts.remove(&link);
                if let Some(flight) = state.flights.remove(&link) {
                    flight.cancel();
                }
                // The durable tombstone already prevents using this private key.
                if self.clean_key(&link).is_err() {
                    tracing::warn!("could not erase a revoked theme peer key");
                }
            }
        }
        let offer = state
            .pending
            .as_ref()
            .filter(|p| supports_colors || p.card.v == VERSION)
            .map(|p| -> Result<_, RpcError> {
                Ok(ThemePeerOffer {
                    id: p.card.key.clone(),
                    card: serde_json::to_string(&p.card).map_err(|_| unavailable())?,
                    expires_at: p.card.expires_at,
                })
            })
            .transpose()?;
        let origin = state.bound.as_ref().map(|(_, o)| o.clone());
        let peers = self
            .links()?
            .into_iter()
            .filter(|l| supports_colors || l.local.v == VERSION)
            .map(|l| {
                let phase = if origin.is_none() {
                    ThemePeerPhase::Unavailable
                } else if origin.as_ref() != Some(&l.local.origin) {
                    ThemePeerPhase::NeedsPairing
                } else if let Err(phase) = self.key(&l) {
                    phase
                } else {
                    state
                        .attempts
                        .get(&l.id)
                        .map_or(ThemePeerPhase::Waiting, |a| a.phase)
                };
                ThemePeerInfo {
                    peer: preview(&l),
                    phase,
                }
            })
            .collect();
        ctx.if_registered_desktop(pid, || ())
            .ok_or_else(forbidden)?;
        Ok(ThemePeerState {
            supports_colors,
            installation: self.0.machine.0.clone(),
            origin,
            offer,
            preview: comparison,
            peers,
        })
    }
}
fn candidate(pending: &Pending, text: &str, time: u64) -> Result<Link, RpcError> {
    let invalid = || RpcError::bad_request("invalid theme peer card or identical installations");
    if text.len() > MAX_BYTES {
        return Err(invalid());
    }
    let peer: Card = serde_json::from_str(text).map_err(|_| invalid())?;
    if !matches!(peer.v, VERSION | COLORS_VERSION) || peer.v != pending.card.v {
        return Err(RpcError::new(
            ErrorCode::UnsupportedVersion,
            "unsupported theme peer card version",
        ));
    }
    crate::devices::validate_pairing_origin(&peer.origin)?;
    if !peer.valid() {
        return Err(invalid());
    }
    if !pending.card.open(time) || !peer.open(time) {
        return Err(conflict());
    }
    let id = link_id(&pending.card, &peer).ok_or_else(invalid)?;
    Ok(Link {
        id,
        local: pending.card.clone(),
        peer,
    })
}
