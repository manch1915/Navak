//! Pairings belong to the bound listener. Serializing listener changes with the
//! desktop and phone operations prevents a retired listener from issuing a grant.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use navak_ipc::{
    Call, ConnectionContext, ErrorCode, PairingConfirm, PairingList, PairingOffered, PairingPhase,
    PairingScope, PairingSummary, Reply, RpcError,
};
use navak_remote::{
    Clock, Device, DeviceToken, OsEntropy, PairingClaim, PairingConfig, PairingError, PairingId,
    PairingLink, PairingState, Pairings, Scope,
};
use navak_store::Store;

use super::Journal;

/// Compare origins exactly as browsers serialize URL.origin. The QR encoder
/// accepts ASCII hostnames, IPv4 and bracketed IPv6.
pub(crate) fn validate_pairing_origin(origin: &str) -> Result<(), RpcError> {
    let invalid = || RpcError::bad_request("expected a canonical HTTPS origin");
    if origin.len() > 270 || !origin.starts_with("https://") {
        return Err(invalid());
    }
    let url = reqwest::Url::parse(origin).map_err(|_| invalid())?;
    if url.origin().ascii_serialization() != origin || url.port() == Some(0) {
        return Err(invalid());
    }
    let host = url.host_str().ok_or_else(invalid)?;
    if !host.starts_with('[')
        && (host.len() > 253
            || !host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }))
    {
        return Err(invalid());
    }
    Ok(())
}

struct Active {
    origin: String,
    sessions: Arc<Pairings>,
}

#[derive(Clone)]
pub(super) struct PairingService {
    active: Arc<Mutex<Option<Active>>>,
    clock: Arc<dyn Clock>,
}

impl PairingService {
    pub(super) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            active: Arc::default(),
            clock,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Active>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn activate(
        &self,
        origin: &str,
        store: Store,
    ) -> Result<Arc<PairingListener>, RpcError> {
        validate_pairing_origin(origin)?;
        let sessions = Arc::new(Pairings::new(
            PairingConfig::default(),
            self.clock.clone(),
            Arc::new(OsEntropy),
            Arc::new(Journal),
        ));
        let listener = Arc::new(PairingListener {
            service: self.clone(),
            generation: Arc::downgrade(&sessions),
            store,
        });
        *self.lock() = Some(Active {
            origin: origin.to_owned(),
            sessions,
        });
        Ok(listener)
    }

    pub(super) fn owner_call(
        &self,
        call: Call,
        ctx: &ConnectionContext,
    ) -> Result<Reply, RpcError> {
        let active = self.lock();
        let Some(pid) = ctx.desktop_pid() else {
            return Err(navak_ipc::roles::forbidden(call.method()));
        };
        if !ctx.role().is_owner() || ctx.is_closed() {
            return Err(navak_ipc::roles::forbidden(call.method()));
        }
        match call {
            Call::PairingList => Ok(Reply::PairingList(
                active
                    .as_ref()
                    .map_or_else(PairingList::default, Active::list),
            )),
            Call::PairingOffer(request) => bound(&active)?
                .offer(&request.origin)
                .map(Reply::PairingOffered),
            Call::PairingConfirm(claim) => bound(&active)?
                .confirm(claim, || ctx.if_registered_desktop(pid, || ()).is_some())
                .map(|()| Reply::Done),
            Call::PairingRefuse(target) => bound(&active)?.refuse(&target.id).map(|()| Reply::Done),
            other => Err(navak_ipc::roles::forbidden(other.method())),
        }
    }
}

fn bound(active: &Option<Active>) -> Result<&Active, RpcError> {
    active
        .as_ref()
        .ok_or_else(|| RpcError::new(ErrorCode::Unavailable, "pairing listener is unavailable"))
}

impl Active {
    fn list(&self) -> PairingList {
        let pairings = self
            .sessions
            .open()
            .into_iter()
            .filter_map(|item| {
                let state = match item.state {
                    PairingState::Offered => PairingPhase::Offered,
                    PairingState::AwaitingConfirmation {
                        device_name,
                        key_fingerprint,
                        check_code,
                    } => PairingPhase::AwaitingConfirmation {
                        device_name,
                        key_fingerprint,
                        check_code,
                    },
                    PairingState::Confirmed => PairingPhase::Confirmed,
                    PairingState::Refused
                    | PairingState::Expired
                    | PairingState::Completed { .. } => return None,
                };
                Some(PairingSummary {
                    id: item.id.to_string(),
                    expires_at: item.expires_at,
                    state,
                })
            })
            .collect();
        PairingList {
            origin: Some(self.origin.clone()),
            pairings,
        }
    }

    fn offer(&self, origin: &str) -> Result<PairingOffered, RpcError> {
        if origin != self.origin {
            return Err(RpcError::conflict("pairing origin has changed"));
        }
        let offer = self.sessions.offer().map_err(owner_error)?;
        let encoded = PairingLink::new(origin, &offer).and_then(|link| link.to_qr());
        let Ok(qr) = encoded else {
            let _ = self.sessions.refuse(&offer.id);
            return Err(RpcError::internal("could not encode the pairing QR"));
        };
        let width = qr.width();
        let qr_width = u16::try_from(width).map_err(|_| RpcError::internal("invalid QR width"))?;
        let mut qr_modules = Vec::with_capacity(width * width);
        for y in 0..width {
            for x in 0..width {
                qr_modules.push(qr.is_dark(x, y));
            }
        }
        Ok(PairingOffered {
            id: offer.id.to_string(),
            code: offer.code,
            expires_at: offer.expires_at,
            qr_width,
            qr_modules,
        })
    }

    fn confirm(
        &self,
        claim: PairingConfirm,
        registered: impl FnOnce() -> bool,
    ) -> Result<(), RpcError> {
        let id = PairingId::from_wire(&claim.id);
        let matches_claim = self.sessions.open().into_iter().any(|row| {
            row.id == id
                && matches!(row.state, PairingState::AwaitingConfirmation {
                key_fingerprint, check_code, ..
            } if key_fingerprint == claim.key_fingerprint && check_code == claim.check_code)
        });
        if !matches_claim {
            return Err(RpcError::conflict("pairing claim has changed or expired"));
        }
        let scopes = claim
            .scopes
            .into_iter()
            .map(|scope| match scope {
                PairingScope::Read => Scope::Read,
                PairingScope::Send => Scope::Send,
                PairingScope::Approve => Scope::Approve,
            })
            .collect();
        // The listener lock excludes every competing transition. Accept the
        // decision only while this desktop connection is still registered.
        if !registered() {
            return Err(navak_ipc::roles::forbidden("pairing.confirm"));
        }
        self.sessions.confirm(&id, scopes).map_err(owner_error)
    }

    fn refuse(&self, id: &str) -> Result<(), RpcError> {
        self.sessions
            .refuse(&PairingId::from_wire(id))
            .map_err(owner_error)
    }
}

fn owner_error(err: PairingError) -> RpcError {
    match err {
        PairingError::TooMany => RpcError::new(ErrorCode::LimitReached, "too many open pairings"),
        PairingError::Entropy(_) | PairingError::Store(_) => {
            RpcError::internal("could not complete pairing operation")
        }
        _ => RpcError::conflict("pairing has changed or expired"),
    }
}

/// Capability for one particular bound listener. The generation guard covers
/// the whole operation, including token insertion in SQLite.
pub(crate) struct PairingListener {
    service: PairingService,
    generation: Weak<Pairings>,
    store: Store,
}

impl PairingListener {
    fn current<'a>(&self, guard: &'a Option<Active>) -> Result<&'a Pairings, PairingError> {
        guard
            .as_ref()
            .filter(|active| self.generation.ptr_eq(&Arc::downgrade(&active.sessions)))
            .map(|active| active.sessions.as_ref())
            .ok_or(PairingError::UnknownPairing)
    }

    pub(crate) fn deactivate(&self) {
        let mut active = self.service.lock();
        if self.current(&active).is_ok() {
            *active = None;
        }
    }

    pub(crate) fn claim(
        &self,
        code: &str,
        name: &str,
        key_hex: &str,
    ) -> Result<PairingClaim, PairingError> {
        self.current(&self.service.lock())?
            .claim(code, name, key_hex)
    }

    pub(crate) fn status(&self, id: &PairingId, secret: &str) -> Option<PairingState> {
        self.current(&self.service.lock()).ok()?.status(id, secret)
    }

    pub(crate) fn finish(
        &self,
        id: &PairingId,
        secret: &str,
    ) -> Result<(Device, DeviceToken), PairingError> {
        self.current(&self.service.lock())?
            .finish(id, secret, &self.store)
    }
}

impl Drop for PairingListener {
    fn drop(&mut self) {
        self.deactivate();
    }
}

#[cfg(test)]
mod tests;
