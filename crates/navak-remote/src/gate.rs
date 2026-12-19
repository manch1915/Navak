//! The gate every remote connection and call goes through: token → device, device +
//! method → allowed or not, and revocation.

use std::sync::Arc;

use crate::audit::{AuditAction, AuditEntry, AuditLog, AuditOutcome, journal_method};
use crate::clock::{Clock, DAY, MINUTE, Millis};
use crate::device::{Device, DeviceId, Scope, Scopes};
use crate::error::{AuthError, Forbidden, StoreError};
use crate::limit::{LimitConfig, Limiter};
use crate::policy::{self, rule_for};
use crate::port::ConnectionPort;
use crate::risk::OutboxRisks;
use crate::store::DeviceStore;
use crate::token::{TOKEN_BYTES, TokenHash};

/// Gate settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateConfig {
    /// A device unused for longer than this is refused (its token dies on its own).
    pub idle_limit: Millis,
    /// How often a busy connection refreshes the device's "last seen" in the store.
    pub touch_every: Millis,
    /// Call rate per device and the lockout after failed sign-ins per peer.
    pub limits: LimitConfig,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            idle_limit: 30 * DAY,
            touch_every: 60 * MINUTE,
            limits: LimitConfig::default(),
        }
    }
}

/// The fixed actions on an existing phone permission card.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PermissionStep {
    /// Read the exact input before an owner decision.
    Review,
    /// Issue the final receipt for a card requiring a second confirmation.
    Confirm,
    /// Submit one approval to the existing session actor.
    Allow,
}

/// An authenticated remote client: the `Remote { device, scopes }` kind of caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCaller {
    /// The device.
    pub device: DeviceId,
    /// Its name, for the journal shown in the window.
    pub name: String,
    /// Its scopes when it signed in; every call re-reads them.
    pub scopes: Scopes,
}

impl RemoteCaller {
    /// Server-assigned origin for this authenticated grant. Authorizing a new call
    /// still goes through the gate, which refreshes the stored scopes.
    pub fn client_kind(&self) -> navak_core::devices::ClientKind<'_> {
        navak_core::devices::ClientKind::Remote {
            device: self.device.as_str(),
            scopes: &self.scopes,
        }
    }
}

enum Credential {
    Known(Device),
    Unknown,
    Malformed,
}

/// Authentication, authorization and revocation of remote devices.
pub struct RemoteGate {
    config: GateConfig,
    store: Arc<dyn DeviceStore>,
    audit: Arc<dyn AuditLog>,
    clock: Arc<dyn Clock>,
    port: Arc<dyn ConnectionPort>,
    risks: Arc<dyn OutboxRisks>,
    limiter: Limiter,
}

impl RemoteGate {
    /// The idle expiry used when an authorized change is committed by the device store.
    pub fn idle_limit(&self) -> Millis {
        self.config.idle_limit
    }

    /// A gate over `store`, journaling to `audit`, closing connections through `port`
    /// and reading the risk of outbox entries through `risks`.
    pub fn new(
        config: GateConfig,
        store: Arc<dyn DeviceStore>,
        audit: Arc<dyn AuditLog>,
        clock: Arc<dyn Clock>,
        port: Arc<dyn ConnectionPort>,
        risks: Arc<dyn OutboxRisks>,
    ) -> Self {
        Self {
            limiter: Limiter::new(config.limits),
            config,
            store,
            audit,
            clock,
            port,
            risks,
        }
    }

    /// Check the token a connection presents. `peer` keys the lockout (the address the
    /// listener sees, or the tunnel's user header when there is one).
    ///
    /// Every refusal should reach the client as the same "unauthorized"; the variants are
    /// for the journal.
    pub fn authenticate(&self, peer: &str, presented: &str) -> Result<RemoteCaller, AuthError> {
        let now = self.clock.now();
        self.check_peer(peer, now)?;
        let found = self.credential(presented)?;
        self.sign_in(peer, now, found)
    }

    /// Authenticate behind a shared proxy. Only recognized live grants have
    /// their own budget; all other attempts share one anonymous budget.
    pub fn authenticate_proxied(&self, presented: &str) -> Result<RemoteCaller, AuthError> {
        let now = self.clock.now();
        let found = self.credential(presented)?;
        let peer = match &found {
            Credential::Known(device)
                if !device.is_revoked() && !device.is_idle(now, self.config.idle_limit) =>
            {
                format!("proxy:device:{}", device.id)
            }
            _ => "proxy:anonymous".to_owned(),
        };
        self.check_peer(&peer, now)?;
        self.sign_in(&peer, now, found)
    }

    fn check_peer(&self, peer: &str, now: Millis) -> Result<(), AuthError> {
        self.limiter
            .check_lock(peer, now)
            .map_err(|until| AuthError::Locked { until })
    }

    fn credential(&self, presented: &str) -> Result<Credential, StoreError> {
        if presented.len() != TOKEN_BYTES * 2
            || !presented
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Ok(Credential::Malformed);
        }
        let hash = TokenHash::of(presented);
        Ok(match self.store.by_token_hash(hash)? {
            Some(device) if device.token_hash == hash => Credential::Known(device),
            _ => Credential::Unknown,
        })
    }

    fn sign_in(
        &self,
        peer: &str,
        now: Millis,
        found: Credential,
    ) -> Result<RemoteCaller, AuthError> {
        let device = match found {
            Credential::Known(device) => device,
            Credential::Unknown => {
                self.refuse_sign_in(peer, now, None, "unknown_token");
                return Err(AuthError::UnknownToken);
            }
            Credential::Malformed => {
                self.refuse_sign_in(peer, now, None, "malformed");
                return Err(AuthError::Malformed);
            }
        };
        if device.is_revoked() {
            self.refuse_sign_in(peer, now, Some(device.id), "revoked");
            return Err(AuthError::Revoked);
        }
        if device.is_idle(now, self.config.idle_limit) {
            self.refuse_sign_in(peer, now, Some(device.id), "idle");
            return Err(AuthError::Idle);
        }
        if !self.store.touch(&device.id, device.token_hash, now)? {
            self.refuse_sign_in(peer, now, Some(device.id), "revoked");
            return Err(AuthError::Revoked);
        }
        self.limiter.record_success(peer);
        self.journal(
            now,
            Some(device.id.clone()),
            AuditAction::SignIn,
            AuditOutcome::Allowed,
        );
        Ok(RemoteCaller {
            device: device.id,
            name: device.name,
            scopes: device.scopes,
        })
    }

    /// Whether `caller` may call `method` with `raw_params` (the JSON text of `params`).
    ///
    /// The device is read again first, so a device revoked while its connection stays open
    /// is refused at its next call (the listener also closes such connections through
    /// [`ConnectionPort`]). Then the rate limit, then the allow-list by method name: the
    /// parameters are not parsed for a method that is not on it. An `outbox.decide`
    /// approval asks [`OutboxRisks`] for the entry's risk here, before the call runs:
    /// only a low-risk entry may be approved remotely; any entry may be rejected.
    pub fn authorize(
        &self,
        caller: &RemoteCaller,
        method: &str,
        raw_params: Option<&str>,
    ) -> Result<(), Forbidden> {
        self.authorize_call(caller, method, raw_params, None)
    }

    /// The phone's conversation page requires both a visible (readable) session and
    /// permission to send. Charge one call and journal the combined decision once.
    pub fn authorize_phone_send(
        &self,
        caller: &RemoteCaller,
        params: Option<&str>,
    ) -> Result<(), Forbidden> {
        self.authorize_call(caller, "sessions.send", params, Some(Scope::Read))
    }

    /// Charge and authorize the dedicated phone notification endpoint.
    /// Its operation applies only to the device identified by the credential.
    ///
    /// # Errors
    /// Revoked or stale device, missing read permission, or exceeded call budget.
    pub fn authorize_push_subscription(&self, caller: &RemoteCaller) -> Result<(), Forbidden> {
        self.authorize_projection(caller, "push.subscription", Scope::Read)
    }

    /// Authorize only the phone's pending-card projection.
    ///
    /// # Errors
    /// Revoked or stale device, missing approval grant or exhausted request budget.
    pub fn authorize_phone_pending(&self, caller: &RemoteCaller) -> Result<(), Forbidden> {
        self.authorize_projection(caller, "phone.pending", Scope::Approve)
    }

    /// Admit a bounded result read. The engine also checks the per-session owner grant.
    ///
    /// # Errors
    /// Revoked device, missing read permission, or exhausted read budget.
    pub fn authorize_phone_tool_result(&self, caller: &RemoteCaller) -> Result<(), Forbidden> {
        self.authorize_projection(caller, "phone.tool_result", Scope::Read)
    }

    /// Charge and authorize the phone's single-card rejection endpoint.
    pub fn authorize_phone_reject(&self, caller: &RemoteCaller) -> Result<(), Forbidden> {
        self.authorize_projection(caller, "phone.reject", Scope::Approve)
    }

    /// Check the current approve grant and charge this fixed card operation.
    pub fn authorize_phone_permission(
        &self,
        caller: &RemoteCaller,
        step: PermissionStep,
    ) -> Result<(), Forbidden> {
        let method = match step {
            PermissionStep::Review => "phone.permission.review",
            PermissionStep::Confirm => "phone.permission.confirm",
            PermissionStep::Allow => "phone.permission.allow-once",
        };
        self.authorize_projection(caller, method, Scope::Approve)
    }

    /// Authenticate and charge a fixed step on an outgoing card.
    pub fn authorize_phone_outgoing(
        &self,
        caller: &RemoteCaller,
        step: PermissionStep,
    ) -> Result<(), Forbidden> {
        let operation = match step {
            PermissionStep::Review => "phone.outbox.review",
            PermissionStep::Confirm => "phone.outbox.confirm",
            PermissionStep::Allow => "phone.outbox.approve",
        };
        self.authorize_projection(caller, operation, Scope::Approve)
    }

    fn authorize_projection(
        &self,
        caller: &RemoteCaller,
        method: &str,
        scope: Scope,
    ) -> Result<(), Forbidden> {
        self.authorize_device(caller, method, |scopes| {
            if scopes.contains(scope) {
                Ok(())
            } else {
                Err(Forbidden::Scope {
                    method: method.into(),
                    scope: scope.as_str(),
                })
            }
        })
    }

    fn authorize_call(
        &self,
        caller: &RemoteCaller,
        method: &str,
        raw_params: Option<&str>,
        also_required: Option<Scope>,
    ) -> Result<(), Forbidden> {
        self.authorize_device(caller, method, |scopes| {
            if let Some(scope) = also_required.filter(|scope| !scopes.contains(*scope)) {
                return Err(Forbidden::Scope {
                    method: method.to_owned(),
                    scope: scope.as_str(),
                });
            }
            policy::authorize_with(scopes, method, raw_params, self.risks.as_ref())
        })
    }

    fn authorize_device(
        &self,
        caller: &RemoteCaller,
        method: &str,
        authorize: impl FnOnce(&crate::Scopes) -> Result<(), Forbidden>,
    ) -> Result<(), Forbidden> {
        let now = self.clock.now();
        let device = match self.store.get(&caller.device) {
            Ok(Some(d)) if !d.is_revoked() && !d.is_idle(now, self.config.idle_limit) => d,
            _ => {
                self.journal_call(now, caller, method, Some("no_longer_authorized"));
                return Err(Forbidden::NoLongerAuthorized);
            }
        };
        if let Err(retry_at) = self.limiter.allow_call(device.id.as_str(), now) {
            self.journal_call(now, caller, method, Some("rate_limited"));
            return Err(Forbidden::RateLimited { retry_at });
        }
        let decision = authorize(&device.scopes);
        if let Err(refused) = decision {
            self.journal_call(now, caller, method, Some("forbidden"));
            return Err(refused);
        }
        if now.saturating_sub(device.last_seen_at) >= self.config.touch_every
            && !matches!(
                self.store.touch(&device.id, device.token_hash, now),
                Ok(true)
            )
        {
            self.journal_call(now, caller, method, Some("no_longer_authorized"));
            return Err(Forbidden::NoLongerAuthorized);
        }
        // Reading is not journaled one call at a time: a phone that follows a session
        // would fill the journal with subscriptions. Every change and every refusal is.
        let is_read = rule_for(method).is_none_or(|r| r.scope.is_none_or(|s| s == Scope::Read));
        if !is_read {
            self.journal_call(now, caller, method, None);
        }
        Ok(())
    }

    /// Revoke one device: it is refused from now on and its open connections close.
    /// Returns `false` for an unknown device.
    pub fn revoke(&self, id: &DeviceId) -> Result<bool, StoreError> {
        Ok(self.revoke_status(id)?.is_some())
    }

    /// Revoke one device, distinguishing a new change from a retry and an unknown id.
    /// Returns `Some(true)` for a new revocation and `Some(false)` for a previously revoked device.
    pub fn revoke_status(&self, id: &DeviceId) -> Result<Option<bool>, StoreError> {
        let now = self.clock.now();
        let changed = self.store.revoke(id, now)?;
        if !changed && self.store.get(id)?.is_none() {
            return Ok(None);
        }
        // Repeat the close on retry even if the earlier request already committed.
        self.port.close_device(id);
        if changed {
            self.journal(
                now,
                Some(id.clone()),
                AuditAction::Revoked,
                AuditOutcome::Allowed,
            );
        }
        Ok(Some(changed))
    }

    /// Revoke every device ("revoke all"). Returns how many were revoked now.
    pub fn revoke_all(&self) -> Result<usize, StoreError> {
        let now = self.clock.now();
        let revoked = self.store.revoke_all(now)?;
        let count = revoked.len();
        self.port.close_all();
        for id in revoked {
            self.journal(now, Some(id), AuditAction::Revoked, AuditOutcome::Allowed);
        }
        Ok(count)
    }

    /// Every device, for the window's list.
    pub fn devices(&self) -> Result<Vec<Device>, StoreError> {
        self.store.list()
    }

    fn refuse_sign_in(&self, peer: &str, now: Millis, device: Option<DeviceId>, reason: &str) {
        self.limiter.record_failure(peer, now);
        self.journal(
            now,
            device,
            AuditAction::SignIn,
            AuditOutcome::Refused {
                reason: reason.to_owned(),
            },
        );
    }

    fn journal_call(
        &self,
        now: Millis,
        caller: &RemoteCaller,
        method: &str,
        refused: Option<&str>,
    ) {
        let outcome = match refused {
            None => AuditOutcome::Allowed,
            Some(reason) => AuditOutcome::Refused {
                reason: reason.to_owned(),
            },
        };
        self.journal(
            now,
            Some(caller.device.clone()),
            AuditAction::Call {
                method: journal_method(method),
            },
            outcome,
        );
    }

    fn journal(
        &self,
        at: Millis,
        device: Option<DeviceId>,
        action: AuditAction,
        outcome: AuditOutcome,
    ) {
        self.audit.append(AuditEntry {
            at,
            device,
            action,
            outcome,
        });
    }
}
