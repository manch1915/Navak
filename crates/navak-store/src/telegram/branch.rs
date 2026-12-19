//! The GitHub identity the engine verified for a particular private Telegram card.

use navak_core::outbox::OUTBOX_PENDING_TTL_MS;
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

use super::{TelegramOwnerLink, nonnegative, owner_link};
use crate::{Db, Result};

#[cfg(test)]
mod tests;

/// Local branch evidence retained from verification until dispatch or revocation.
#[derive(Clone, PartialEq, Eq)]
pub struct TelegramBranchGrant {
    /// The private account and the pairing that received the card.
    pub link: TelegramOwnerLink,
    /// Outbox entry shown on the card.
    pub entry_id: String,
    /// Revision shown on the card.
    pub revision: u32,
    /// Exact serialized push pin from the engine's local resolver.
    pub push_pin: String,
    /// Numeric identity of the verified GitHub account.
    pub github_user_id: u64,
    /// Numeric identity of the verified GitHub repository.
    pub github_repository_id: u64,
}

impl std::fmt::Debug for TelegramBranchGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramBranchGrant")
            .field("entry_id", &self.entry_id)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

/// Authority for the current attempt to dispatch a push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramPushDispatch {
    /// The latest explicit approval or retry was made on the desktop.
    Desktop,
    /// Telegram approved the entry under this proof; the engine must reverify it.
    Granted(TelegramBranchGrant),
    /// No current authority exists for this attempt.
    Denied,
}

struct BranchTarget {
    seq: i64,
    state: String,
    created_at: i64,
    pin: String,
}

fn branch_target(conn: &Connection, id: &str, revision: u32) -> Result<Option<BranchTarget>> {
    Ok(conn
        .query_row(
            "SELECT e.seq,e.state,e.created_at,p.pin FROM outbox e
         JOIN outbox_push_pin p ON p.entry_seq=e.seq
         WHERE e.id=?1 AND e.revision=?2 AND e.class='git_push'
           AND e.shell IN ('posix','cmd','powershell')
           AND e.mcp_server IS NULL AND e.mcp_tool IS NULL
           AND e.mcp_arguments IS NULL AND e.mcp_fingerprint IS NULL
           AND NOT EXISTS (SELECT 1 FROM reply_runs r WHERE r.outbox_id=e.id)",
            params![id, revision],
            |r| {
                Ok(BranchTarget {
                    seq: r.get(0)?,
                    state: r.get(1)?,
                    created_at: r.get(2)?,
                    pin: r.get(3)?,
                })
            },
        )
        .optional()?)
}

impl BranchTarget {
    fn saved_grant(
        &self,
        conn: &Connection,
        id: &str,
        revision: u32,
    ) -> Result<Option<(TelegramBranchGrant, Option<i64>)>> {
        Ok(conn.query_row(
            "SELECT g.bot_id,g.user_id,g.link_id,g.github_user_id,g.github_repository_id,g.approval_log_id
             FROM telegram_branch_grants g JOIN telegram_owners o
               ON o.bot_id=g.bot_id AND o.link_id=g.link_id AND o.user_id=g.user_id AND o.chat_id=g.user_id
             WHERE g.entry_seq=?1 AND g.revision=?2 AND g.push_pin=?3
               AND o.bot_id=(SELECT CAST(value AS INTEGER) FROM settings WHERE key='telegram.verified_bot')",
            params![self.seq, revision, self.pin],
            |r| Ok((TelegramBranchGrant {
                link: TelegramOwnerLink { bot: r.get(0)?, user: r.get(1)?, link_id: r.get(2)? },
                entry_id: id.to_owned(), revision, push_pin: self.pin.clone(),
                github_user_id: nonnegative(r, 3)?, github_repository_id: nonnegative(r, 4)?,
            }, r.get(5)?)),
        ).optional()?)
    }
}

pub(super) fn pending_card(
    conn: &Connection,
    user: i64,
    id: &str,
    revision: u32,
) -> Result<Option<TelegramBranchGrant>> {
    let Some(target) = branch_target(conn, id, revision)? else {
        return Ok(None);
    };
    if target.state != "pending" {
        return Ok(None);
    }
    Ok(target
        .saved_grant(conn, id, revision)?
        .and_then(|(g, decision)| (decision.is_none() && g.link.user == user).then_some(g)))
}

/// Resolve the pending envelope's actual key. Even another valid branch card cannot
/// authorize this press, and an unclaimed button cannot authorize any press.
pub(super) fn matching_button(
    conn: &Connection,
    bot: i64,
    owner_update: (i64, i64),
    id: &str,
    revision: u32,
) -> Result<bool> {
    let (owner, update) = owner_update;
    let key: Option<String> = conn.query_row(
        "SELECT json_extract(pending,'$.Owner.inbound.Button.key') FROM telegram_updates
         WHERE bot_id=?1 AND update_id=?2 AND json_type(pending,'$.Owner.inbound.Button.key')='array'",
        params![bot,update], |r| r.get(0)
    ).optional()?;
    let Some(bytes) = key.and_then(|s| serde_json::from_str::<[u8; 16]>(&s).ok()) else {
        return Ok(false);
    };
    let key: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM telegram_buttons WHERE bot_id=?1 AND key=?2 AND chat_id=?3 AND used=1
           AND json_extract(action,'$.Decide.decision.Outbox.outbox_id')=?4
           AND json_extract(action,'$.Decide.decision.Outbox.revision')=?5
           AND json_extract(action,'$.Decide.decision.Outbox.choice')='Send'
           AND json_extract(action,'$.Decide.risk')='Low')",
        params![bot,key,owner,id,revision], |r| r.get(0),
    )?)
}

impl Db {
    /// Binds a locally verified push target to its private card. Multiple deliveries
    /// of the same revision can only reuse the original proof.
    pub fn record_telegram_branch_card(
        &mut self,
        grant: &TelegramBranchGrant,
        at: i64,
    ) -> Result<bool> {
        let (Ok(user_id), Ok(repository_id)) = (
            i64::try_from(grant.github_user_id),
            i64::try_from(grant.github_repository_id),
        ) else {
            return Ok(false);
        };
        if user_id == 0
            || repository_id == 0
            || grant.link.bot <= 0
            || grant.link.user <= 0
            || grant.push_pin.is_empty()
        {
            return Ok(false);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(target) = branch_target(&tx, &grant.entry_id, grant.revision)? else {
            return Ok(false);
        };
        if target.state != "pending"
            || target.created_at < at.saturating_sub(OUTBOX_PENDING_TTL_MS)
            || target.pin != grant.push_pin
            || owner_link(&tx, grant.link.user)?.as_ref() != Some(&grant.link)
        {
            return Ok(false);
        }
        tx.execute("INSERT INTO telegram_branch_grants
            (entry_seq,revision,bot_id,user_id,link_id,push_pin,github_user_id,github_repository_id)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
            ON CONFLICT(entry_seq) DO UPDATE SET revision=excluded.revision,bot_id=excluded.bot_id,
              user_id=excluded.user_id,link_id=excluded.link_id,push_pin=excluded.push_pin,
              github_user_id=excluded.github_user_id,github_repository_id=excluded.github_repository_id,
              approval_log_id=NULL WHERE telegram_branch_grants.revision<>excluded.revision",
            params![target.seq,grant.revision,grant.link.bot,grant.link.user,grant.link.link_id,
                    grant.push_pin,user_id,repository_id])?;
        let matches = target
            .saved_grant(&tx, &grant.entry_id, grant.revision)?
            .is_some_and(|(stored, decision)| stored == *grant && decision.is_none());
        tx.commit()?;
        Ok(matches)
    }

    /// Loads the displayed proof for the engine's second verification. The decision
    /// transaction rechecks the link, target, deadline and authorizing update.
    pub fn telegram_branch_card(
        &self,
        user: i64,
        id: &str,
        revision: u32,
    ) -> Result<Option<TelegramBranchGrant>> {
        let tx = self.conn.unchecked_transaction()?;
        let card = pending_card(&tx, user, id, revision)?;
        tx.commit()?;
        Ok(card)
    }

    /// Resolves the latest explicit decision and its proof in one SQLite snapshot.
    /// Engine transitions such as claiming a send never replace the person's decision.
    pub fn telegram_push_dispatch(&self, id: &str, revision: u32) -> Result<TelegramPushDispatch> {
        let tx = self.conn.unchecked_transaction()?;
        let decision: Option<(i64,String,Option<i64>)> = tx.query_row(
            "SELECT l.id,l.actor,l.telegram_user_id FROM outbox_log l JOIN outbox e ON e.seq=l.entry_seq
             WHERE e.id=?1 AND e.revision=?2 AND e.state IN ('approved','sending')
               AND l.step IN ('approve','retry') ORDER BY l.id DESC LIMIT 1",
            params![id, revision], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?;
        let dispatch = match decision {
            Some((_, actor, None)) if actor == "owner" => TelegramPushDispatch::Desktop,
            Some((log_id, actor, Some(user))) if actor == "telegram" => {
                let Some(target) = branch_target(&tx, id, revision)? else {
                    return Ok(TelegramPushDispatch::Denied);
                };
                match target.saved_grant(&tx, id, revision)? {
                    Some((g, Some(approval))) if g.link.user == user && approval == log_id => {
                        TelegramPushDispatch::Granted(g)
                    }
                    _ => TelegramPushDispatch::Denied,
                }
            }
            _ => TelegramPushDispatch::Denied,
        };
        tx.commit()?;
        Ok(dispatch)
    }
}
