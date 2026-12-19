//! Authenticated phone card review and durable decisions on pending requests.
use crate::{Db, Error, OutboxChange, Result, db::now_ms, devices};
use navak_core::{
    model::SessionId,
    outbox::{OUTBOX_PENDING_TTL_MS, OutboxActor, OutboxEntry, OutboxStep},
};
use navak_remote::{Clock, DeviceId, Millis, Scope, Scopes, SystemClock, TokenHash};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// Engine-owned locator for one card.
#[derive(Clone)]
pub enum PhoneCard {
    /// Immutable manager request and its tool label.
    Permission(SessionId, String, String),
    /// SQLite insertion sequence.
    Outbox(u64),
}

/// Internal fields bound to a displayed card.
pub struct PhoneReview {
    /// Verified owner route and exact body, loaded only for affirmative review.
    pub outgoing: Option<PhoneOutgoing>,
    /// Interactive session of this row.
    pub session: SessionId,
    /// Current project directory, checked and pinned before admission.
    pub path: String,
    /// Session working directory used by the ordinary owner policy.
    pub cwd: String,
    /// Complete session title for outbound masking.
    pub title: String,
    /// Server-assigned row or request identity.
    pub identity: String,
    /// Current edit revision, zero for an immutable agent request.
    pub revision: u32,
    /// Tool name or outbox class for outbound masking.
    pub label: String,
}

/// The exact native delivery bound to an affirmative phone decision.
#[derive(serde::Serialize, PartialEq, Eq)]
pub struct PhoneOutgoing {
    /// Same destination string as the local outbox card.
    pub recipient: String,
    /// Complete body of the pending revision.
    pub body: String,
    /// Local pairing generation, signed but never returned to the phone.
    route: String,
    expires: i64,
}

impl navak_remote::OutboxRisks for PhoneReview {
    fn risk(&self, entry: &str) -> Option<navak_remote::Risk> {
        (self.identity == entry && self.outgoing.is_some()).then_some(navak_remote::Risk::Low)
    }
}

/// Current grant and proof of the displayed target.
pub struct PhoneReject {
    /// Server-assigned device identity.
    pub device: DeviceId,
    /// Scopes shown at authorization.
    pub scopes: Scopes,
    /// Token digest, compared inside the write transaction.
    pub credential: TokenHash,
    /// Idle period configured by the remote gate.
    pub idle_limit: Millis,
    /// Engine locator for the displayed card.
    pub card: PhoneCard,
    /// Verify the displayed fields and return a project pin and safe public reference.
    pub check: Box<ReviewCheck>,
}
type ReviewCheck = dyn FnOnce(&PhoneReview) -> Result<(Box<dyn Send>, String)> + Send;

/// One irreversible decision on the existing permission request.
pub enum PhoneDecision {
    /// Decline once.
    Deny,
    /// Accept once, pinning the reviewed state through the SQLite commit.
    AllowOnce {
        /// Run the commit only under the owner policy checked for this card.
        while_permitted: Box<PermissionPolicy>,
        /// Live mask set which protected the displayed arguments.
        masks: navak_redact::SharedKnown,
        /// Mask revision included in the owner's receipt.
        generation: u64,
        /// Original list ticket deadline in Unix milliseconds.
        expires: i64,
    },
    /// Approve the exact outbox route checked inside this write transaction.
    ApproveOutgoing {
        /// Live mask set for the displayed recipient and message.
        masks: navak_redact::SharedKnown,
        /// Revision of the displayed masks.
        generation: u64,
        /// Deadline of the reviewed receipt.
        expires: i64,
    },
}

type PermissionPolicy = dyn FnOnce(&mut dyn FnMut()) + Send;

fn commit_reviewed(
    tx: rusqlite::Transaction<'_>,
    masks: &navak_redact::SharedKnown,
    generation: u64,
    expires: i64,
) -> Result<()> {
    masks
        .at_generation(generation, |_| {
            if now_ms() >= expires {
                return Err(Error::PhoneTargetChanged);
            }
            Ok(tx.commit()?)
        })
        .unwrap_or(Err(Error::PhoneTargetChanged))
}

fn current(conn: &Connection, card: &PhoneCard, outgoing: bool) -> Result<PhoneReview> {
    let (session, identity, revision, label) = match card {
        PhoneCard::Permission(session,id,tool) => (session.clone(),id.clone(),0,tool.clone()),
        PhoneCard::Outbox(seq) => conn.query_row(
            "SELECT session_id,id,revision,class FROM outbox WHERE seq=? AND state='pending' AND created_at>=?",
            params![seq,now_ms().saturating_sub(OUTBOX_PENDING_TTL_MS)],
            |r| Ok((SessionId(r.get(0)?), r.get(1)?, r.get(2)?, r.get(3)?))
        ).optional()?.ok_or(Error::PhoneTargetChanged)?,
    };
    let (path, title, cwd) =
        Db::pending_session_in(conn, &session)?.ok_or(Error::PhoneTargetChanged)?;
    let outgoing = if outgoing {
        owner_message(conn, &identity, revision)?
    } else {
        None
    };
    Ok(PhoneReview {
        outgoing,
        session,
        path,
        cwd,
        title,
        identity,
        revision,
        label,
    })
}

fn owner_message(conn: &Connection, id: &str, revision: u32) -> Result<Option<PhoneOutgoing>> {
    let Some(link) = crate::telegram::verified_owner_link(conn, None)? else {
        return Ok(None);
    };
    if link.bot <= 0
        || link.user <= 0
        || !crate::telegram::pinned_owner_reply(conn, &link, id, revision, "pending")?
    {
        return Ok(None);
    }
    let (_, entry) = crate::outbox::read_entry(conn, id)?;
    if entry.class != "message" || entry.recipient != link.recipient_card() {
        return Ok(None);
    }
    Ok(Some(PhoneOutgoing {
        recipient: entry.recipient,
        body: entry.text,
        route: link.reply_pin(),
        expires: entry.created_at.saturating_add(OUTBOX_PENDING_TTL_MS),
    }))
}

impl Db {
    /// Read only the fields used to identify a pending card.
    pub fn phone_review(&self, card: &PhoneCard) -> Result<PhoneReview> {
        current(&self.conn, card, false)
    }

    /// Read the complete card in one snapshot with a live approve grant.
    pub fn inspect_phone_outgoing(&mut self, proof: PhoneReject) -> Result<(PhoneReview, String)> {
        let tx = self.conn.transaction()?;
        let device = Self::phone_approver(&tx, &proof)?;
        if !matches!(proof.card, PhoneCard::Outbox(_)) {
            return Err(Error::PhoneTargetChanged);
        }
        let row = current(&tx, &proof.card, true)?;
        let (_held, reference) = (proof.check)(&row)?;
        if device.is_idle(SystemClock.now(), proof.idle_limit) {
            return Err(Error::PhoneUnauthorized);
        }
        Ok((row, reference))
    }

    /// Use the same state transition and revision check as local Reject.
    pub fn reject_phone_outbox(&mut self, proof: PhoneReject) -> Result<OutboxEntry> {
        self.decide_phone_outbox(proof, PhoneDecision::Deny)
    }

    /// Make the existing outbox transition with the reviewed grant held through commit.
    pub fn decide_phone_outbox(
        &mut self,
        proof: PhoneReject,
        decision: PhoneDecision,
    ) -> Result<OutboxEntry> {
        if !matches!(proof.card, PhoneCard::Outbox(_)) {
            return Err(Error::PhoneTargetChanged);
        }
        let step = match decision {
            PhoneDecision::Deny => OutboxStep::Reject,
            PhoneDecision::ApproveOutgoing { .. } => OutboxStep::Approve,
            PhoneDecision::AllowOnce { .. } => return Err(Error::PhoneTargetChanged),
        };
        self.commit_phone_decision(proof, "outbox", decision, |tx, review| {
            if step == OutboxStep::Approve && review.outgoing.is_none() {
                return Err(Error::PhoneTargetChanged);
            }
            Ok(Db::step_in(
                tx,
                &OutboxChange {
                    id: review.identity,
                    step,
                    actor: OutboxActor::Owner,
                    at: now_ms(),
                    expected_revision: Some(review.revision),
                    operation_id: None,
                    failure: None,
                    result: None,
                },
                false,
                |_| Ok(()),
            )?
            .entry)
        })
        .map(|(entry, _held)| entry)
    }

    /// Commit the owner decision before the actor polls any adapter transport.
    /// The unique request locator is the durable claim. Unknown delivery is never retried.
    pub fn decide_phone_permission(
        &mut self,
        proof: PhoneReject,
        decision: PhoneDecision,
    ) -> Result<Box<dyn Send>> {
        if !matches!(proof.card, PhoneCard::Permission(..))
            || matches!(decision, PhoneDecision::ApproveOutgoing { .. })
        {
            return Err(Error::PhoneTargetChanged);
        }
        self.commit_phone_decision(proof, "permission", decision, |_, _| Ok(()))
            .map(|((), held)| held)
    }

    /// Record that the adapter accepted the committed decision.
    pub fn phone_decision_delivered(&mut self, request: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE phone_rejections SET delivered=1 WHERE kind='permission' AND locator=? AND delivered=0",
            [request],
        )?;
        if changed != 1 {
            return Err(Error::PhoneTargetChanged);
        }
        Ok(())
    }

    /// Validate a review without claiming the request or writing a decision.
    pub fn inspect_phone_permission(&mut self, proof: PhoneReject) -> Result<String> {
        let tx = self.conn.transaction()?;
        let device = Self::phone_approver(&tx, &proof)?;
        let PhoneCard::Permission(_, ref id, _) = proof.card else {
            return Err(Error::PhoneTargetChanged);
        };
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM phone_rejections WHERE kind='permission' AND locator=?)",
            [id],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Error::PhoneTargetChanged);
        }
        let review = current(&tx, &proof.card, false)?;
        let (_held, reference) = (proof.check)(&review)?;
        if device.is_idle(SystemClock.now(), proof.idle_limit) {
            return Err(Error::PhoneUnauthorized);
        }
        Ok(reference)
    }

    fn phone_approver(conn: &Connection, proof: &PhoneReject) -> Result<navak_remote::Device> {
        let device =
            devices::current_device(conn, &proof.device)?.ok_or(Error::PhoneUnauthorized)?;
        if device.is_revoked() || device.token_hash != proof.credential {
            return Err(Error::PhoneUnauthorized);
        }
        if !device.scopes.contains(Scope::Approve) || device.scopes != proof.scopes {
            return Err(Error::PhoneForbidden);
        }
        Ok(device)
    }

    fn commit_phone_decision<T>(
        &mut self,
        proof: PhoneReject,
        kind: &str,
        decision: PhoneDecision,
        decide: impl FnOnce(&rusqlite::Transaction<'_>, PhoneReview) -> Result<T>,
    ) -> Result<(T, Box<dyn Send>)> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let device = Self::phone_approver(&tx, &proof)?;
        let review = current(
            &tx,
            &proof.card,
            matches!(decision, PhoneDecision::ApproveOutgoing { .. }),
        )?;
        let (held, reference) = (proof.check)(&review)?;
        if device.is_idle(SystemClock.now(), proof.idle_limit) {
            return Err(Error::PhoneUnauthorized);
        }
        // SQLite sequence and the manager-assigned request UUID are never agent input.
        let locator = match &proof.card {
            PhoneCard::Outbox(seq) => seq.to_string(),
            PhoneCard::Permission(_, id, _) => uuid::Uuid::parse_str(id)
                .map_err(|_| Error::PhoneTargetChanged)?
                .to_string(),
        };
        let claimed = tx.execute(
            "INSERT INTO phone_rejections(device_id,kind,locator,card_ref,decided_at,decision) VALUES(?,?,?,?,?,?) ON CONFLICT DO NOTHING",
            params![proof.device.as_str(), kind, locator, reference, now_ms(), match decision { PhoneDecision::Deny => "deny", PhoneDecision::ApproveOutgoing { .. } => "approve", PhoneDecision::AllowOnce { .. } => "allow_once" }],
        )?;
        if claimed != 1 {
            return Err(Error::PhoneTargetChanged);
        }
        let queue_deadline = review
            .outgoing
            .as_ref()
            .map_or(i64::MAX, |card| card.expires);
        let result = decide(&tx, review)?;
        match decision {
            PhoneDecision::Deny => tx.commit()?,
            PhoneDecision::AllowOnce {
                masks,
                generation,
                expires,
                while_permitted,
            } => {
                let mut pending = Some(tx);
                let mut committed = Err(Error::PhoneTargetChanged);
                while_permitted(&mut || {
                    if let Some(tx) = pending.take() {
                        committed = commit_reviewed(tx, &masks, generation, expires);
                    }
                });
                committed?;
            }
            PhoneDecision::ApproveOutgoing {
                masks,
                generation,
                expires,
            } => {
                commit_reviewed(tx, &masks, generation, expires.min(queue_deadline))?;
            }
        }
        Ok((result, held))
    }
}

#[cfg(test)]
mod outgoing_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::outbox::{NewOutboxEntry, OutboxState, TextSource};

    #[test]
    fn permission_review_uses_the_same_cwd_as_the_session_policy() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Db::open(dir.path().join("fixture.db")).unwrap();
        let worktree = navak_core::model::SessionWorktree {
            path: r"C:\fixture-work".into(),
            repo: r"C:\fixture-repo".into(),
            branch: "fixture".into(),
            base: "0".repeat(40),
        };
        let new = crate::sessions::tests::new_session(&worktree.path);
        let session = db.create_session_in(&new, Some(&worktree)).unwrap();
        let card = PhoneCard::Permission(session.id, "fixture".into(), "commandExecution".into());
        let row = db.phone_review(&card).unwrap();
        assert_eq!(row.path, worktree.repo);
        assert_eq!(row.cwd, session.cwd);
        assert_ne!(row.path, row.cwd);
    }

    #[test]
    fn phone_rejection_rechecks_grant_target_and_revision_before_any_log_or_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.db");
        let mut db = Db::open(&path).unwrap();
        let id = db
            .create_session(&crate::sessions::tests::new_session("C:/fixture"))
            .unwrap()
            .id;
        db.set_custom_title(&id, Some("Shown")).unwrap();
        let device = DeviceId::parse(&"1".repeat(32)).unwrap();
        let hash = TokenHash::of("fixture");
        db.conn.execute("INSERT INTO remote_devices(id,name,public_key,token_sha256,scopes,created_at,last_seen_at)
            VALUES(?1,'Fixture',?2,?3,4,0,?4)",params![device.as_str(), &[2u8;32][..],hash.as_bytes().as_slice(),SystemClock.now()]).unwrap();
        let (entry, _) = db
            .enqueue_outbox(&NewOutboxEntry {
                idempotency_key: "fixture".into(),
                session_id: id.clone(),
                class: "message".into(),
                recipient: "private-fixture-recipient".into(),
                text: "private-fixture-text".into(),
                source: TextSource::Agent,
                translation: None,
                cwd: None,
                created_at: now_ms(),
            })
            .unwrap();
        let seq: u64 = db
            .conn
            .query_row("SELECT seq FROM outbox", [], |r| r.get(0))
            .unwrap();
        let proof = |revision| PhoneReject {
            device: device.clone(),
            scopes: [Scope::Approve].into_iter().collect(),
            credential: hash,
            idle_limit: navak_remote::GateConfig::default().idle_limit,
            card: PhoneCard::Outbox(seq),
            check: Box::new(move |row| {
                if row.revision != revision || row.title != "Shown" {
                    return Err(Error::PhoneTargetChanged);
                }
                Ok((Box::new(()), "fixture-ref".into()))
            }),
        };
        let rev = entry.revision;
        for scopes in [1, 2, 3] {
            db.conn
                .execute("UPDATE remote_devices SET scopes=?", [scopes])
                .unwrap();
            assert!(matches!(
                db.reject_phone_outbox(proof(rev)),
                Err(Error::PhoneForbidden)
            ));
        }
        db.conn
            .execute("UPDATE remote_devices SET scopes=4,revoked_at=1", [])
            .unwrap();
        assert!(matches!(
            db.reject_phone_outbox(proof(rev)),
            Err(Error::PhoneUnauthorized)
        ));
        db.conn
            .execute("UPDATE remote_devices SET revoked_at=NULL", [])
            .unwrap();
        db.set_custom_title(&id, Some("Replaced")).unwrap();
        assert!(matches!(
            db.reject_phone_outbox(proof(rev)),
            Err(Error::PhoneTargetChanged)
        ));
        db.set_custom_title(&id, Some("Shown")).unwrap();
        db.archive_session(&id).unwrap();
        assert!(matches!(
            db.reject_phone_outbox(proof(rev)),
            Err(Error::PhoneTargetChanged)
        ));
        db.unarchive_session(&id).unwrap();
        let edited = db.edit_outbox(&entry.id, "edited", None, now_ms()).unwrap();
        assert!(matches!(
            db.reject_phone_outbox(proof(rev)),
            Err(Error::PhoneTargetChanged)
        ));
        assert_eq!(
            db.outbox_entry(&entry.id).unwrap().state,
            OutboxState::Pending
        );
        assert_eq!(
            db.conn
                .query_row("SELECT count(*) FROM phone_rejections", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            db.reject_phone_outbox(proof(edited.revision))
                .unwrap()
                .state,
            OutboxState::Rejected
        );
        drop(db);
        let mut db = Db::open(path).unwrap();
        assert!(matches!(
            db.reject_phone_outbox(proof(edited.revision)),
            Err(Error::PhoneTargetChanged)
        ));
        let audit: (String, String, String, String, i64) = db
            .conn
            .query_row(
                "SELECT device_id,kind,locator,card_ref,count(*) FROM phone_rejections",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(
            audit,
            (
                device.as_str().into(),
                "outbox".into(),
                seq.to_string(),
                "fixture-ref".into(),
                1
            )
        );
        assert_eq!(
            db.outbox_log(&entry.id)
                .unwrap()
                .iter()
                .filter(|row| row.step == OutboxStep::Reject)
                .count(),
            1
        );
        let card_id = uuid::Uuid::new_v4().to_string();
        let permission = || PhoneReject {
            card: PhoneCard::Permission(id.clone(), card_id.clone(), "commandExecution".into()),
            ..proof(0)
        };
        let masks = navak_redact::SharedKnown::new();
        let old_generation = masks.generation();
        masks.add(["synthetic-late-mask"]);
        for (generation, expires) in [(old_generation, i64::MAX), (masks.generation(), now_ms())] {
            let decision = PhoneDecision::AllowOnce {
                while_permitted: Box::new(|commit| commit()),
                masks: masks.clone(),
                generation,
                expires,
            };
            assert!(matches!(
                db.decide_phone_permission(permission(), decision),
                Err(Error::PhoneTargetChanged)
            ));
        }
        db.conn
            .execute("UPDATE remote_devices SET revoked_at=1", [])
            .unwrap();
        assert!(matches!(
            db.inspect_phone_permission(permission()),
            Err(Error::PhoneUnauthorized)
        ));
        assert_eq!(
            db.conn
                .query_row(
                    "SELECT count(*) FROM phone_rejections WHERE kind='permission'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }
}
