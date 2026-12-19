//! Durable incoming updates for Telegram. Each bot owns its own cursor.

use navak_core::outbox::{OUTBOX_PENDING_TTL_MS, OutboxEntry, OutboxStep};
use rusqlite::{OptionalExtension as _, Transaction, params};

use crate::{Db, Result};

mod branch;
pub use branch::{TelegramBranchGrant, TelegramPushDispatch};

// Telegram retains unconfirmed updates for 24 hours. After a week of silence
// the next update ID may be lower than the previous one.
const DAY_SECONDS: i64 = 24 * 60 * 60;

fn sqlite_integer(value: u64) -> rusqlite::Result<i64> {
    i64::try_from(value).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn nonnegative(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(column)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
}

/// A callback action issued for a particular chat and engine run.
pub struct TelegramButton {
    /// A serialized button action containing the target and decision.
    pub action_json: String,
    /// Chat that received the button.
    pub chat_id: i64,
    /// Run that issued it.
    pub generation: u64,
    /// Deadline on the issuing run's monotonic clock.
    pub expires_at_ms: u64,
}

/// Outcome of atomically claiming an inline button.
pub enum TelegramClaim {
    /// Unknown to this bot.
    Missing,
    /// Claimed on an earlier press.
    Used,
    /// Payload claimed by this press.
    Fresh(TelegramButton),
}

/// The private destination verified during local pairing. Relinking renews its ID.
#[derive(Clone, PartialEq, Eq)]
pub struct TelegramOwnerLink {
    /// Bot identity confirmed through getMe.
    pub bot: i64,
    /// In a paired private conversation the user and chat have the same ID.
    pub user: i64,
    /// Opaque generation recorded by the database for this pairing.
    pub link_id: String,
}

impl TelegramOwnerLink {
    /// Exact destination displayed on the local card.
    pub fn recipient_card(&self) -> String {
        format!("Telegram {} · bot {}", self.user, self.bot)
    }

    /// Typed pin used only for native self-chat deliveries. The reply ledger binds the body.
    pub fn reply_pin(&self) -> String {
        format!(
            "telegram-owner:v1:{}:{}:{}",
            self.bot, self.user, self.link_id
        )
    }
}

fn owner_link(conn: &rusqlite::Connection, user: i64) -> Result<Option<TelegramOwnerLink>> {
    verified_owner_link(conn, Some(user))
}

pub(crate) fn verified_owner_link(
    conn: &rusqlite::Connection,
    user: Option<i64>,
) -> Result<Option<TelegramOwnerLink>> {
    Ok(conn.query_row(
        "SELECT bot_id,user_id,link_id FROM telegram_owners
         WHERE bot_id=(SELECT CAST(value AS INTEGER) FROM settings WHERE key='telegram.verified_bot')
           AND (?1 IS NULL OR user_id=?1) AND chat_id=user_id AND link_id IS NOT NULL",
        [user], |r| Ok(TelegramOwnerLink { bot: r.get(0)?, user: r.get(1)?, link_id: r.get(2)? }),
    ).optional()?)
}

/// Only the reply pipeline can commit a route pin. Display names and shell commands
/// are never interpreted as a destination. A later edit or relink invalidates the pin.
pub(crate) fn pinned_owner_reply(
    conn: &rusqlite::Connection,
    link: &TelegramOwnerLink,
    entry: &str,
    revision: u32,
    state: &str,
) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM outbox e
         JOIN reply_runs r ON r.outbox_id=e.id AND r.session_id=e.session_id
         JOIN reply_route_pins p ON p.reply_id=r.id AND p.pin=?3
         WHERE e.id=?1 AND e.revision=?2 AND e.state=?5 AND e.edited=0
           AND e.shell IS NULL AND e.mcp_server IS NULL AND e.mcp_tool IS NULL
           AND e.idempotency_key='reply:'||r.id||':'||p.revision
           AND json_extract(r.data,'$.revision')=p.revision
           AND json_extract(r.data,'$.approved_revision')=p.revision
           AND json_extract(r.data,'$.stage')=CASE ?5 WHEN 'pending' THEN 'approved' ELSE 'sending' END
           AND json_extract(r.data,'$.channel')='telegram'
           AND json_extract(r.data,'$.recipient')=?4
           AND json_extract(r.data,'$.thread') IS NULL
           AND json_extract(r.data,'$.text')=e.body)",
        params![entry, revision, link.reply_pin(), link.user.to_string(), state], |r| r.get(0),
    )?)
}

impl Db {
    /// The currently verified private link for this exact user.
    pub fn telegram_owner_link(&self, user: i64) -> Result<Option<TelegramOwnerLink>> {
        owner_link(&self.conn, user)
    }

    /// Whether the linked owner may approve this pending reply revision from Telegram.
    pub fn telegram_owner_reply(&self, user: i64, entry: &str, revision: u32) -> Result<bool> {
        let Some(link) = self.telegram_owner_link(user)? else {
            return Ok(false);
        };
        pinned_owner_reply(&self.conn, &link, entry, revision, "pending")
    }

    /// Rechecks the claimed reply immediately before its first HTTP poll.
    pub fn telegram_reply_dispatch(
        &self,
        link: &TelegramOwnerLink,
        entry: &str,
        revision: u32,
    ) -> Result<bool> {
        pinned_owner_reply(&self.conn, link, entry, revision, "sending")
    }

    /// Saved speech destination of the currently verified bot and its linked private chat.
    pub fn telegram_voice_consent(&self) -> Result<Option<(i64, i64, String)>> {
        Ok(self.conn.query_row(
            "SELECT bot_id,user_id,voice_consent FROM telegram_owners
             WHERE bot_id=(SELECT CAST(value AS INTEGER) FROM settings WHERE key='telegram.verified_bot')
               AND chat_id=user_id AND voice_consent IS NOT NULL",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?)
    }

    /// Records the local owner's choice only while that private account is still linked.
    pub fn set_telegram_voice_consent(
        &mut self,
        user: i64,
        link: &str,
        consent: Option<&str>,
    ) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE telegram_owners SET voice_consent=?2
             WHERE bot_id=(SELECT CAST(value AS INTEGER) FROM settings WHERE key='telegram.verified_bot')
               AND user_id=?1 AND chat_id=?1 AND link_id=?3",
            params![user, consent, link],
        )? == 1)
    }

    /// Local identifier for the current private link, renewed even if the same account links again.
    pub fn telegram_voice_link(&self, user: i64) -> Result<Option<String>> {
        Ok(self.telegram_owner_link(user)?.map(|link| link.link_id))
    }

    /// Applies one local outgoing decision for a still-authorized private button update.
    /// Revoking a link clears its pending updates, even if the same account links again.
    /// Returns the committed snapshot only for a new decision on the displayed revision.
    pub fn telegram_outbox_decision(
        &mut self,
        bot: i64,
        owner_update: (i64, i64),
        id: &str,
        revision: u32,
        step: OutboxStep,
        at: i64,
    ) -> Result<Option<OutboxEntry>> {
        self.apply_outbox_decision(bot, owner_update, (id, revision), step, None, at)
    }

    /// Approves only the particular branch grant verified a second time by the engine.
    pub fn telegram_branch_decision(
        &mut self,
        bot: i64,
        owner_update: (i64, i64),
        id: &str,
        revision: u32,
        grant: &TelegramBranchGrant,
        at: i64,
    ) -> Result<Option<OutboxEntry>> {
        self.apply_outbox_decision(
            bot,
            owner_update,
            (id, revision),
            OutboxStep::Approve,
            Some(grant),
            at,
        )
    }

    fn apply_outbox_decision(
        &mut self,
        bot: i64,
        owner_update: (i64, i64),
        target: (&str, u32),
        step: OutboxStep,
        branch_grant: Option<&TelegramBranchGrant>,
        at: i64,
    ) -> Result<Option<OutboxEntry>> {
        let (id, revision) = target;
        if !matches!(
            step,
            OutboxStep::Reject | OutboxStep::Postpone | OutboxStep::Approve
        ) {
            return Ok(None);
        }
        let (owner, update) = owner_update;
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if step == OutboxStep::Approve {
            let Some(link) = owner_link(&tx, owner)? else {
                return Ok(None);
            };
            if link.bot != bot {
                return Ok(None);
            }
            let authorized = if let Some(fresh) = branch_grant {
                fresh.link == link
                    && fresh.entry_id == id
                    && fresh.revision == revision
                    && branch::pending_card(&tx, owner, id, revision)?.as_ref() == Some(fresh)
                    && branch::matching_button(&tx, bot, owner_update, id, revision)?
            } else {
                pinned_owner_reply(&tx, &link, id, revision, "pending")?
            };
            if !authorized {
                return Ok(None);
            }
        }
        let operation = format!("telegram:{bot}:{owner}:{revision}:{}", step.as_str());
        let seq: Option<i64> = tx
            .query_row(
                "SELECT e.seq FROM outbox e JOIN telegram_owners o ON o.bot_id=?1
             JOIN telegram_updates u ON u.bot_id=o.bot_id AND u.update_id=?3
             WHERE o.user_id=?2 AND o.chat_id=?2
               AND json_extract(u.pending, '$.Owner.owner.user_id')=o.user_id
               AND json_extract(u.pending, '$.Owner.owner.chat_id')=o.chat_id
               AND json_type(u.pending, '$.Owner.inbound.Button')='object'
               AND e.id=?4 AND e.revision=?5 AND e.state='pending' AND e.created_at>=?6 AND e.class<>?8
               AND NOT EXISTS (SELECT 1 FROM outbox_log l WHERE l.entry_seq=e.seq
                               AND l.actor='telegram' AND l.operation_id=?7)",
                params![
                    bot,
                    owner,
                    update,
                    id,
                    revision,
                    at.saturating_sub(OUTBOX_PENDING_TTL_MS),
                    operation,
                    crate::PREVIEW_LAUNCH_CLASS
                ],
                |row| row.get(0),
            )
            .optional()?;
        let Some(seq) = seq else { return Ok(None) };
        let to = if step == OutboxStep::Reject {
            tx.execute(
                "UPDATE outbox SET state='rejected',decided_at=?2,finished_at=?2 WHERE seq=?1",
                params![seq, at],
            )?;
            "rejected"
        } else if step == OutboxStep::Approve {
            tx.execute(
                "UPDATE outbox SET state='approved',decided_at=?2 WHERE seq=?1",
                params![seq, at],
            )?;
            "approved"
        } else {
            "pending"
        };
        tx.execute("INSERT INTO outbox_log (entry_seq,at,actor,step,from_state,to_state,operation_id,telegram_user_id)
                    VALUES (?1,?2,'telegram',?3,'pending',?4,?5,?6)",
            params![seq,at,step.as_str(),to,operation,owner])?;
        if branch_grant.is_some() && tx.execute(
            "UPDATE telegram_branch_grants SET approval_log_id=?2 WHERE entry_seq=?1 AND approval_log_id IS NULL",
            params![seq, tx.last_insert_rowid()],
        )? != 1 {
            return Ok(None);
        }
        // A replay cannot apply this update a second time or select another operation.
        tx.execute(
            "UPDATE telegram_updates SET pending=NULL WHERE bot_id=?1 AND update_id=?2",
            params![bot, update],
        )?;
        let (_, entry) = crate::outbox::read_entry(&tx, id)?;
        tx.commit()?;
        Ok(Some(entry))
    }

    /// The private Telegram account linked to this bot.
    pub fn telegram_owner(&self, bot: i64) -> Result<Option<(i64, i64)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT user_id, chat_id FROM telegram_owners WHERE bot_id = ?1",
                [bot],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Persists the owner confirmed in the local window.
    pub fn set_telegram_owner(&mut self, bot: i64, user: i64, chat: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        let replaced: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM telegram_owners
            WHERE bot_id=?1 AND (user_id<>?2 OR chat_id<>?3))",
            params![bot, user, chat],
            |r| r.get(0),
        )?;
        if replaced {
            Self::revoke_bot(&tx, bot)?;
        }
        tx.execute(
            "INSERT INTO telegram_owners(bot_id, user_id, chat_id) VALUES (?1, ?2, ?3)
            ON CONFLICT(bot_id) DO NOTHING",
            params![bot, user, chat],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Unlinks the account and revokes outstanding actions atomically.
    pub fn clear_telegram_owner(&mut self, bot: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::revoke_bot(&tx, bot)?;
        tx.commit()?;
        Ok(())
    }

    /// Disables polling and revokes the most recently authenticated bot in one commit.
    pub fn disable_telegram(&mut self) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO settings(key,value) VALUES ('telegram.enabled','false')
            ON CONFLICT(key) DO UPDATE SET value='false'",
            [],
        )?;
        let bot = Self::verified_bot(&tx)?;
        if let Some(bot) = bot {
            Self::revoke_bot(&tx, bot)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn verified_bot(tx: &Transaction<'_>) -> Result<Option<i64>> {
        Ok(tx
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM settings
            WHERE key='telegram.verified_bot'",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Records getMe's id. A different credential account starts without previous grants.
    pub fn verify_telegram_bot(&mut self, bot: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        if let Some(previous) = Self::verified_bot(&tx)?
            && previous != bot
        {
            Self::revoke_bot(&tx, previous)?;
            Self::revoke_bot(&tx, bot)?;
        }
        tx.execute(
            "INSERT INTO settings(key,value) VALUES ('telegram.verified_bot',?1)
            ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [bot.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn revoke_bot(tx: &Transaction<'_>, bot: i64) -> Result<()> {
        tx.execute("DELETE FROM telegram_owners WHERE bot_id = ?1", [bot])?;
        tx.execute("DELETE FROM telegram_reply_routes WHERE bot_id = ?1", [bot])?;
        tx.execute("DELETE FROM telegram_buttons WHERE bot_id = ?1", [bot])?;
        tx.execute(
            "UPDATE telegram_updates SET pending=NULL, target_session=NULL, delivery_key=NULL WHERE bot_id = ?1 AND pending IS NOT NULL",
            [bot],
        )?;
        Ok(())
    }

    /// The current destination for new messages of this linked private account.
    pub fn telegram_selected_session(
        &self,
        bot: i64,
        user: i64,
        chat: i64,
    ) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT selected_session FROM telegram_owners WHERE bot_id=?1 AND user_id=?2 AND chat_id=?3",
            params![bot,user,chat], |r| r.get(0)).optional()?.flatten())
    }

    /// Changes the destination only for an account that still holds this bot's link.
    pub fn select_telegram_session(
        &self,
        bot: i64,
        user: i64,
        chat: i64,
        session: Option<&str>,
    ) -> Result<()> {
        self.conn.execute("UPDATE telegram_owners SET selected_session=?4 WHERE bot_id=?1 AND user_id=?2 AND chat_id=?3",
            params![bot,user,chat,session])?;
        Ok(())
    }

    /// Sets the edit window for this private link, or closes just the specified prompt.
    /// The deadline is Unix seconds. No draft text is retained here.
    pub fn telegram_voice_edit_prompt(
        &self,
        bot: i64,
        owner: (i64, i64),
        message: i64,
        until: Option<i64>,
    ) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE telegram_owners
             SET voice_edit_message=CASE WHEN ?5 IS NOT NULL THEN ?4 END,voice_edit_until=?5
             WHERE bot_id=?1 AND user_id=?2 AND chat_id=?3
               AND (?5 IS NOT NULL OR voice_edit_message=?4)",
            params![bot, owner.0, owner.1, message, until],
        )? == 1)
    }

    /// Keeps at most 256 Telegram message ids per linked account for reply routing.
    pub fn remember_telegram_reply_route(
        &mut self,
        bot: i64,
        user: i64,
        chat: i64,
        message: i64,
        session: &str,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::remember_reply_route(&tx, bot, user, chat, message, session)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn remember_owner_receipt(
        tx: &Transaction<'_>,
        link: &TelegramOwnerLink,
        message: i64,
        session: &str,
    ) -> Result<()> {
        if owner_link(tx, link.user)?.as_ref() == Some(link) {
            Self::remember_reply_route(tx, link.bot, link.user, link.user, message, session)?;
        }
        Ok(())
    }

    fn remember_reply_route(
        tx: &Transaction<'_>,
        bot: i64,
        user: i64,
        chat: i64,
        message: i64,
        session: &str,
    ) -> Result<()> {
        tx.execute("INSERT INTO telegram_reply_routes(bot_id,user_id,chat_id,message_id,session_id)
            SELECT bot_id,user_id,chat_id,?4,?5 FROM telegram_owners WHERE bot_id=?1 AND user_id=?2 AND chat_id=?3
            ON CONFLICT DO NOTHING",params![bot,user,chat,message,session])?;
        tx.execute("DELETE FROM telegram_reply_routes WHERE bot_id=?1 AND user_id=?2 AND chat_id=?3 AND message_id IN
            (SELECT message_id FROM telegram_reply_routes WHERE bot_id=?1 AND user_id=?2 AND chat_id=?3 ORDER BY message_id DESC LIMIT -1 OFFSET 256)",
            params![bot,user,chat])?;
        Ok(())
    }

    /// Pins the ordinary session route at acceptance. A text intended for a voice edit
    /// retains only its receipt. Times are (local receipt, Telegram message), in Unix
    /// seconds, so input written during an edit cannot become a command on late arrival.
    pub fn record_telegram_text(
        &self,
        bot: i64,
        id: i64,
        times: (i64, i64),
        payload: &str,
        owner: (i64, i64),
        reply: Option<i64>,
    ) -> Result<bool> {
        let (now, message_date) = times;
        self.prune_telegram_updates(bot, now)?;
        let key = format!("telegram:{bot}:{}:{id}", owner.0);
        Ok(self.conn.execute("WITH owner AS (
                SELECT * FROM telegram_owners WHERE bot_id=?1 AND user_id=?5 AND chat_id=?6
            ), input AS (
                SELECT EXISTS(SELECT 1 FROM owner WHERE voice_edit_message=?7 OR
                              (?7 IS NULL AND voice_edit_until >= min(?3,?9))) AS draft,
                       (SELECT CASE WHEN ?7 IS NULL THEN o.selected_session ELSE
                            (SELECT session_id FROM telegram_reply_routes WHERE bot_id=o.bot_id
                             AND user_id=o.user_id AND chat_id=o.chat_id AND message_id=?7) END
                        FROM owner o) AS target
            )
            INSERT INTO telegram_updates(bot_id,update_id,received_at,pending,delivery_key,target_session)
            SELECT ?1,?2,?3,CASE WHEN NOT draft THEN ?4 END,CASE WHEN NOT draft THEN ?8 END,
                   CASE WHEN NOT draft THEN target END FROM input WHERE true
            ON CONFLICT(bot_id,update_id) DO NOTHING",params![bot,id,now,payload,owner.0,owner.1,reply,key,message_date])? == 1)
    }

    /// The bound target of a still-pending update while its owner remains linked.
    pub fn telegram_text_target(
        &self,
        bot: i64,
        id: i64,
        user: i64,
        chat: i64,
    ) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT u.target_session FROM telegram_updates u JOIN telegram_owners o ON o.bot_id=u.bot_id
            WHERE u.bot_id=?1 AND u.update_id=?2 AND u.pending IS NOT NULL AND o.user_id=?3 AND o.chat_id=?4",
            params![bot,id,user,chat], |r|r.get(0)).optional()?.flatten())
    }

    /// Remembers an inline keyboard. A retired keyboard is eligible for cleanup in any run.
    pub fn remember_telegram_prompt(
        &self,
        bot: i64,
        generation: Option<u64>,
        chat: i64,
        message: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO telegram_prompts(bot_id, generation, chat_id, message_id)
            VALUES (?1, COALESCE(?2, -1), ?3, ?4) ON CONFLICT(bot_id, chat_id, message_id)
            DO UPDATE SET generation = excluded.generation",
            params![
                bot,
                generation.map(sqlite_integer).transpose()?,
                chat,
                message
            ],
        )?;
        Ok(())
    }

    /// Forgets the keyboard once it is no longer active.
    pub fn forget_telegram_prompt(&self, bot: i64, chat: i64, message: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM telegram_prompts WHERE bot_id = ?1 AND chat_id = ?2 AND message_id = ?3",
            params![bot, chat, message],
        )?;
        Ok(())
    }

    /// A bounded page of retired and earlier-run keyboards. Only an acknowledged edit removes a row.
    pub fn earlier_telegram_prompts(
        &self,
        bot: i64,
        generation: u64,
        after: Option<(i64, i64)>,
        limit: u32,
    ) -> Result<Vec<(i64, i64)>> {
        let (chat, message) = after.unwrap_or((i64::MIN, i64::MIN));
        let mut stmt = self.conn.prepare_cached(
            "SELECT chat_id, message_id FROM telegram_prompts WHERE bot_id=?1 AND generation<>?2
             AND (chat_id,message_id)>(?3,?4) ORDER BY chat_id,message_id LIMIT ?5",
        )?;
        Ok(stmt
            .query_map(
                params![bot, sqlite_integer(generation)?, chat, message, limit],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Most recent committed step for an outgoing Telegram card.
    pub fn telegram_outbox_last_step(&self, id: &str) -> Result<OutboxStep> {
        Ok(self.conn.query_row(
            "SELECT l.step FROM outbox_log l JOIN outbox e ON e.seq=l.entry_seq
             WHERE e.id=?1 ORDER BY l.id DESC LIMIT 1",
            [id],
            |row| Ok(OutboxStep::parse(&row.get::<_, String>(0)?)),
        )?)
    }

    /// Binds a new opaque key to a button action. Reusing a key fails.
    pub fn insert_telegram_button(
        &self,
        bot: i64,
        key: &str,
        button: &TelegramButton,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO telegram_buttons(bot_id, key, action, chat_id, generation, expires_at_ms)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                bot,
                key,
                button.action_json,
                button.chat_id,
                sqlite_integer(button.generation)?,
                sqlite_integer(button.expires_at_ms)?
            ],
        )?;
        Ok(())
    }

    /// Only the first claim can return the action, including across connections.
    pub fn claim_telegram_button(&mut self, bot: i64, key: &str) -> Result<TelegramClaim> {
        self.claim_telegram_press(bot, key, None, |_| None)
    }

    /// Claims a press and persists a valid session selection before consuming its button.
    /// The context is the pressing chat, issuing generation and elapsed milliseconds.
    pub fn claim_telegram_press(
        &mut self,
        bot: i64,
        key: &str,
        context: Option<(i64, u64, u64)>,
        selection: impl FnOnce(&str) -> Option<String>,
    ) -> Result<TelegramClaim> {
        let tx = self.conn.transaction()?;
        let claimed = tx.query_row("UPDATE telegram_buttons SET used = 1
            WHERE bot_id = ?1 AND key = ?2 AND used = 0 RETURNING action, chat_id, generation, expires_at_ms",
            params![bot, key], |r| Ok(TelegramButton {
                action_json: r.get(0)?, chat_id: r.get(1)?, generation: nonnegative(r, 2)?, expires_at_ms: nonnegative(r, 3)?,
            })).optional()?;
        let result = if let Some(button) = claimed {
            if let Some((chat, generation, elapsed)) = context
                && button.chat_id == chat
                && button.generation == generation
                && elapsed < button.expires_at_ms
                && let Some(session) = selection(&button.action_json)
            {
                tx.execute(
                    "UPDATE telegram_owners SET selected_session=?3 WHERE bot_id=?1 AND chat_id=?2",
                    params![bot, chat, session],
                )?;
            }
            TelegramClaim::Fresh(button)
        } else if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM telegram_buttons WHERE bot_id = ?1 AND key = ?2)",
            params![bot, key],
            |r| r.get::<_, bool>(0),
        )? {
            TelegramClaim::Used
        } else {
            TelegramClaim::Missing
        };
        tx.commit()?;
        Ok(result)
    }

    /// Removes expired buttons and any issued before the current run.
    pub fn purge_telegram_buttons(&self, bot: i64, generation: u64, now_ms: u64) -> Result<()> {
        self.conn.execute("DELETE FROM telegram_buttons WHERE bot_id = ?1 AND (generation <> ?2 OR expires_at_ms <= ?3)",
            params![bot, sqlite_integer(generation)?, i64::try_from(now_ms).unwrap_or(i64::MAX)])?;
        Ok(())
    }

    /// Returns the next offset after reopening the inbox. Old receipts no
    /// longer advance the cursor. Pending work stays available to the worker.
    pub fn telegram_resume_offset(&mut self, bot: i64, now: i64) -> Result<Option<i64>> {
        self.prune_telegram_updates(bot, now)?;
        let highest: Option<i64> = self.conn.query_row(
            "SELECT MAX(update_id) FROM telegram_updates WHERE bot_id = ?1 AND received_at >= ?2",
            params![bot, now.saturating_sub(DAY_SECONDS)],
            |row| row.get(0),
        )?;
        Ok(highest.and_then(|id| id.checked_add(1)))
    }

    /// Whether this bot's inbox already accepted the update.
    pub fn telegram_update_seen(&self, bot: i64, id: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM telegram_updates WHERE bot_id = ?1 AND update_id = ?2)",
            params![bot, id],
            |row| row.get(0),
        )?)
    }

    /// Records an update and its optional work in one statement, including
    /// ignored updates with no payload. A duplicate never replaces pending work.
    pub fn record_telegram_update(
        &self,
        bot: i64,
        id: i64,
        now: i64,
        pending: Option<&str>,
    ) -> Result<bool> {
        self.prune_telegram_updates(bot, now)?;
        Ok(self.conn.execute(
            "INSERT INTO telegram_updates(bot_id, update_id, received_at, pending)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(bot_id, update_id) DO NOTHING",
            params![bot, id, now, pending],
        )? == 1)
    }

    fn prune_telegram_updates(&self, bot: i64, now: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM telegram_updates WHERE bot_id = ?1 AND received_at < ?2 AND pending IS NULL",
            params![bot, now.saturating_sub(DAY_SECONDS)],
        )?;
        Ok(())
    }

    /// Returns the oldest unprocessed action with its idempotency key.
    pub fn next_telegram_action(&self, bot: i64) -> Result<Option<(i64, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT update_id, pending FROM telegram_updates WHERE bot_id = ?1
             AND pending IS NOT NULL ORDER BY update_id LIMIT 1",
                [bot],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Discards the handled action's payload and retains its receipt.
    pub fn finish_telegram_action(&self, bot: i64, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE telegram_updates SET pending=NULL, target_session=NULL, delivery_key=NULL WHERE bot_id = ?1 AND update_id = ?2",
            params![bot, id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_edits_have_only_receipts_after_a_crash_before_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice-edit.db");
        let owner = (7, 7);
        let mut db = Db::open(&path).unwrap();
        db.set_telegram_owner(1, 7, 7).unwrap();
        db.select_telegram_session(1, 7, 7, Some("destination"))
            .unwrap();
        assert!(
            !db.telegram_voice_edit_prompt(1, (8, 8), 99, Some(120))
                .unwrap()
        );
        assert!(
            db.telegram_voice_edit_prompt(1, owner, 99, Some(120))
                .unwrap()
        );
        for (id, reply) in [(1, None), (2, Some(99))] {
            assert!(
                db.record_telegram_text(1, id, (108, 107), "unconfirmed correction", owner, reply)
                    .unwrap()
            );
        }
        // Simulate loss of the worker after accept and before interpretation or finish.
        drop(db);
        let db = Db::open(&path).unwrap();
        assert!(db.next_telegram_action(1).unwrap().is_none());
        // Text sent while editing can first arrive after the local edit window expired.
        db.record_telegram_text(1, 3, (130, 119), "delayed correction", owner, None)
            .unwrap();
        for id in 1..=3 {
            assert!(db.telegram_update_seen(1, id).unwrap());
            assert_eq!(db.telegram_text_target(1, id, 7, 7).unwrap(), None);
            let empty: bool = db
                .conn
                .query_row(
                    "SELECT pending IS NULL AND target_session IS NULL AND delivery_key IS NULL
                FROM telegram_updates WHERE bot_id=1 AND update_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(empty);
        }
        assert!(!db.telegram_voice_edit_prompt(1, owner, 55, None).unwrap());
        db.record_telegram_text(1, 4, (131, 130), "ordinary later input", owner, None)
            .unwrap();
        assert_eq!(
            db.telegram_text_target(1, 4, 7, 7).unwrap().as_deref(),
            Some("destination")
        );
        assert!(db.telegram_voice_edit_prompt(1, owner, 99, None).unwrap());
    }

    #[test]
    fn outbox_press_checks_revision_and_link_and_commits_audit_with_the_decision() {
        use navak_core::outbox::{NewOutboxEntry, OutboxActor, OutboxState, TextSource};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("decisions.db");
        let mut db = Db::open(&path).unwrap();
        let session = db
            .create_session(&crate::sessions::tests::new_session(r"C:\fixture"))
            .unwrap();
        db.verify_telegram_bot(1).unwrap();
        db.set_telegram_owner(1, 7, 7).unwrap();
        let (item, _) = db
            .enqueue_outbox(&NewOutboxEntry {
                session_id: session.id,
                class: "message".into(),
                recipient: "synthetic target".into(),
                text: "synthetic body".into(),
                source: TextSource::Agent,
                translation: None,
                idempotency_key: "test:entry".into(),
                cwd: None,
                created_at: 100,
            })
            .unwrap();
        let press = r#"{"Owner":{"owner":{"user_id":7,"chat_id":7},"inbound":{"Button":{"message_id":123,"query_id":"callback","key":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]}}}}"#;
        for update in 1..=4 {
            db.record_telegram_update(1, update, 1, Some(press))
                .unwrap();
        }
        let apply = |db: &mut Db, owner, update, rev, step| {
            db.telegram_outbox_decision(1, (owner, update), &item.id, rev, step, 200)
                .unwrap()
        };
        assert!(apply(&mut db, 8, 1, 0, OutboxStep::Reject).is_none());
        assert!(apply(&mut db, 7, 1, 0, OutboxStep::Approve).is_none());
        assert!(apply(&mut db, 7, 1, 0, OutboxStep::Send).is_none());
        assert_eq!(
            apply(&mut db, 7, 1, 0, OutboxStep::Postpone).unwrap().state,
            OutboxState::Pending
        );
        drop(db);
        let mut db = Db::open(&path).unwrap();
        assert!(apply(&mut db, 7, 1, 0, OutboxStep::Reject).is_none());
        assert!(apply(&mut db, 7, 2, 0, OutboxStep::Postpone).is_none());
        db.edit_outbox(&item.id, "edited draft", None, 150).unwrap();
        assert!(apply(&mut db, 7, 2, 0, OutboxStep::Reject).is_none());
        db.clear_telegram_owner(1).unwrap();
        db.set_telegram_owner(1, 7, 7).unwrap();
        assert!(apply(&mut db, 7, 2, 1, OutboxStep::Reject).is_none());
        db.record_telegram_update(1, 5, 1, Some(press)).unwrap();
        db.conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_audit BEFORE INSERT ON outbox_log
            BEGIN SELECT RAISE(ABORT,'fixture'); END",
            )
            .unwrap();
        assert!(
            db.telegram_outbox_decision(1, (7, 5), &item.id, 1, OutboxStep::Reject, 200)
                .is_err()
        );
        assert_eq!(
            db.outbox_entry(&item.id).unwrap().state,
            OutboxState::Pending
        );
        db.conn.execute_batch("DROP TRIGGER fail_audit").unwrap();
        assert_eq!(
            apply(&mut db, 7, 5, 1, OutboxStep::Reject).unwrap().state,
            OutboxState::Rejected
        );
        assert!(apply(&mut db, 7, 5, 1, OutboxStep::Reject).is_none());
        let log = db.outbox_log(&item.id).unwrap();
        let decisions: Vec<_> = log
            .iter()
            .filter(|r| r.actor == OutboxActor::Telegram)
            .map(|r| (r.step, r.telegram_user_id))
            .collect();
        assert_eq!(
            decisions,
            [
                (OutboxStep::Postpone, Some(7)),
                (OutboxStep::Reject, Some(7))
            ]
        );
    }

    #[test]
    fn owner_reply_requires_the_current_native_route_and_the_approved_body() {
        use navak_core::outbox::{NewOutboxEntry, TextSource};
        use serde_json::json;

        let mut db = Db::open_in_memory().unwrap();
        let session = db
            .create_session(&crate::sessions::tests::new_session(r"C:\fixture"))
            .unwrap()
            .id;
        db.verify_telegram_bot(42).unwrap();
        db.set_telegram_owner(42, 7, 7).unwrap();
        let pin = db.telegram_owner_link(7).unwrap().unwrap().reply_pin();
        let hold = |db: &mut Db, name: &str, pin: &str| {
            let mut reply = crate::StoredReply {
                id: name.to_owned(),
                session_id: session.clone(),
                outbox_id: None,
                created_at: 100,
                updated_at: 100,
                data: "{}".to_owned(),
            };
            db.save_reply(&reply).unwrap();
            reply.data = json!({"revision":2,"approved_revision":2,"stage":"approved",
                "channel":"telegram","recipient":"7","text":"ready"})
            .to_string();
            let new = NewOutboxEntry {
                session_id: session.clone(),
                class: "message".into(),
                recipient: "Telegram 7 · bot 42".into(),
                text: "ready".into(),
                source: TextSource::Agent,
                translation: None,
                idempotency_key: format!("reply:{name}:2"),
                cwd: None,
                created_at: 100,
            };
            db.hold_reply(&new, &reply, "{}", Some((2, pin)))
                .unwrap()
                .unwrap()
                .0
                .id
        };
        let stale = hold(&mut db, "old-link", &pin);
        let wrong = hold(&mut db, "other-route", "unverified");
        assert!(!db.telegram_owner_reply(7, &wrong, 0).unwrap());
        assert!(db.telegram_owner_reply(7, &stale, 0).unwrap());
        assert!(!db.telegram_owner_reply(8, &stale, 0).unwrap());
        assert!(!db.telegram_owner_reply(7, &stale, 1).unwrap());
        let edited = hold(&mut db, "edited", &pin);
        db.edit_outbox(&edited, "replacement", None, 101).unwrap();
        assert!(!db.telegram_owner_reply(7, &edited, 1).unwrap());
        db.clear_telegram_owner(42).unwrap();
        db.set_telegram_owner(42, 7, 7).unwrap();
        assert!(!db.telegram_owner_reply(7, &stale, 0).unwrap());
    }

    #[test]
    fn committed_selection_and_text_targets_survive_restart_and_owner_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("route.db");
        let mut db = Db::open(&path).unwrap();
        db.set_telegram_owner(1, 7, 7).unwrap();
        db.select_telegram_session(1, 7, 7, Some("old")).unwrap();
        let button = TelegramButton {
            action_json: "new".into(),
            chat_id: 7,
            generation: 3,
            expires_at_ms: 100,
        };
        db.insert_telegram_button(1, "pick", &button).unwrap();
        db.claim_telegram_press(1, "pick", Some((7, 3, 99)), |v| Some(v.into()))
            .unwrap();
        drop(db); // The worker did not acknowledge the press.
        let mut db = Db::open(&path).unwrap();
        assert!(matches!(
            db.claim_telegram_button(1, "pick").unwrap(),
            TelegramClaim::Used
        ));
        for id in 1..=257 {
            db.remember_telegram_reply_route(1, 7, 7, id, "replied")
                .unwrap();
        }
        for (id, reply) in [(20, None), (21, Some(257)), (22, Some(1)), (23, Some(999))] {
            db.record_telegram_text(1, id, (100, 100), "{}", (7, 7), reply)
                .unwrap();
        }
        db.select_telegram_session(1, 7, 7, Some("later")).unwrap();
        assert!(
            !db.record_telegram_text(1, 20, (101, 101), "{}", (7, 7), None)
                .unwrap()
        );
        assert_eq!(
            db.telegram_text_target(1, 20, 7, 7).unwrap().as_deref(),
            Some("new")
        );
        assert_eq!(
            db.telegram_text_target(1, 21, 7, 7).unwrap().as_deref(),
            Some("replied")
        );
        for id in [22, 23] {
            assert_eq!(db.telegram_text_target(1, id, 7, 7).unwrap(), None);
        }
        assert_eq!(db.telegram_text_target(1, 20, 8, 7).unwrap(), None);
        db.set_telegram_owner(1, 8, 8).unwrap();
        assert_eq!(db.telegram_selected_session(1, 8, 8).unwrap(), None);
        assert_eq!(db.next_telegram_action(1).unwrap(), None);
    }

    #[test]
    fn disable_rolls_back_or_revokes_before_reenable_and_bot_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Db::open(dir.path().join("settings.db")).unwrap();
        db.set_setting("telegram.enabled", "true").unwrap();
        db.verify_telegram_bot(1).unwrap();
        for bot in [1, 2] {
            db.set_telegram_owner(bot, 7, 7).unwrap();
            db.select_telegram_session(bot, 7, 7, Some("route"))
                .unwrap();
            db.record_telegram_text(bot, 10, (100, 100), "{}", (7, 7), None)
                .unwrap();
        }
        db.conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_revoke BEFORE DELETE ON telegram_owners
            BEGIN SELECT RAISE(ABORT,'simulated revoke failure'); END;",
            )
            .unwrap();
        assert!(db.disable_telegram().is_err());
        assert_eq!(
            db.setting("telegram.enabled").unwrap().as_deref(),
            Some("true")
        );
        assert_eq!(
            db.telegram_text_target(1, 10, 7, 7).unwrap().as_deref(),
            Some("route")
        );
        db.conn.execute_batch("DROP TRIGGER fail_revoke").unwrap();
        db.disable_telegram().unwrap();
        assert_eq!(
            db.setting("telegram.enabled").unwrap().as_deref(),
            Some("false")
        );
        db.set_setting("telegram.enabled", "true").unwrap();
        db.verify_telegram_bot(1).unwrap();
        assert_eq!(db.telegram_owner(1).unwrap(), None);
        assert_eq!(db.next_telegram_action(1).unwrap(), None);
        assert_eq!(db.telegram_owner(2).unwrap(), Some((7, 7)));
        db.set_telegram_owner(1, 7, 7).unwrap();
        db.verify_telegram_bot(2).unwrap();
        for bot in [1, 2] {
            assert_eq!(db.telegram_owner(bot).unwrap(), None);
            assert_eq!(db.next_telegram_action(bot).unwrap(), None);
        }
    }

    #[test]
    fn queue_insert_and_inbox_receipt_commit_together() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.db");
        let mut db = Db::open(&path).unwrap();
        db.conn.execute_batch("INSERT INTO projects(id,path,name) VALUES(1,'p','p');
            INSERT INTO sessions(id,agent,project_id,cwd,title,state,class,origin,created_at,last_activity_at)
            VALUES('target','claude',1,'p','s','asleep','interactive','navak',0,0);").unwrap();
        db.set_telegram_owner(1, 7, 7).unwrap();
        db.select_telegram_session(1, 7, 7, Some("target")).unwrap();
        let body = r#"{"Owner":{"owner":{"user_id":7,"chat_id":7},"inbound":{"Text":{"message_id":7,"date":1,"text":"input","reply_to":null}}}}"#;
        db.record_telegram_text(1, 42, (1, 1), body, (7, 7), None)
            .unwrap();
        let enqueue =
            "INSERT INTO queue_items(session_id,position,text,status,created_at,client_message_id)
            VALUES('target',0,'input','queued',0,'telegram:1:7:42')";
        let tx = db.conn.transaction().unwrap();
        tx.execute(enqueue, []).unwrap();
        tx.rollback().unwrap();
        assert!(db.next_telegram_action(1).unwrap().is_some());
        db.conn.execute(enqueue, []).unwrap();
        drop(db); // No worker finish before reopening.
        let db = Db::open(&path).unwrap();
        assert_eq!(db.next_telegram_action(1).unwrap(), None);
        assert!(db.telegram_update_seen(1, 42).unwrap());
        assert_eq!(
            db.conn
                .query_row("SELECT COUNT(*) FROM queue_items", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn a_button_is_claimed_once_and_unlink_revokes_only_this_bots_actions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let mut db = Db::open(&path).unwrap();
        let mut second = Db::open(&path).unwrap();
        let button = TelegramButton {
            action_json: "reject".into(),
            chat_id: 7,
            generation: 1,
            expires_at_ms: 4000,
        };
        for bot in [1, 2] {
            db.set_telegram_owner(bot, 7, 7).unwrap();
            db.insert_telegram_button(bot, "key", &button).unwrap();
            db.record_telegram_update(bot, 8, 10, Some("pending"))
                .unwrap();
            db.remember_telegram_prompt(bot, Some(1), 7, 9).unwrap();
        }
        assert!(matches!(
            db.claim_telegram_button(1, "key").unwrap(),
            TelegramClaim::Fresh(_)
        ));
        assert!(matches!(
            second.claim_telegram_button(1, "key").unwrap(),
            TelegramClaim::Used
        ));
        second.clear_telegram_owner(1).unwrap();
        assert_eq!(db.telegram_owner(1).unwrap(), None);
        assert_eq!(db.telegram_owner(2).unwrap(), Some((7, 7)));
        assert!(matches!(
            db.claim_telegram_button(1, "key").unwrap(),
            TelegramClaim::Missing
        ));
        assert!(matches!(
            db.claim_telegram_button(2, "key").unwrap(),
            TelegramClaim::Fresh(_)
        ));
        assert!(db.next_telegram_action(1).unwrap().is_none());
        assert!(db.next_telegram_action(2).unwrap().is_some());
        assert_eq!(
            db.earlier_telegram_prompts(1, 2, None, 8).unwrap(),
            [(7, 9)]
        );
        db.forget_telegram_prompt(1, 7, 9).unwrap();
        assert!(
            db.earlier_telegram_prompts(1, 2, None, 8)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn keyboard_cleanup_pages_keep_unacknowledged_and_skip_active_keyboards() {
        let db = Db::open_in_memory().unwrap();
        for (bot, run, chat, message) in [
            (1, Some(1), 10, 1),
            (1, Some(1), 10, 2),
            (1, Some(1), 20, 1),
            (1, Some(2), 20, 2),
            (2, None, 10, 0),
        ] {
            db.remember_telegram_prompt(bot, run, chat, message)
                .unwrap();
        }
        let page = |after| db.earlier_telegram_prompts(1, 2, after, 2).unwrap();
        assert_eq!(page(None), [(10, 1), (10, 2)]);
        assert_eq!(page(Some((10, 2))), [(20, 1)]);
        db.forget_telegram_prompt(1, 10, 2).unwrap();
        assert_eq!(page(None), [(10, 1), (20, 1)]);
        db.remember_telegram_prompt(1, None, 20, 2).unwrap();
        assert_eq!(page(Some((20, 1))), [(20, 2)]);
    }

    #[test]
    fn restart_keeps_pending_actions_and_separates_bots_with_the_same_update_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        {
            let db = Db::open(&path).unwrap();
            assert!(
                db.record_telegram_update(1, 42, 100, Some("first"))
                    .unwrap()
            );
            assert!(db.record_telegram_update(2, 42, 101, None).unwrap());
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(db.telegram_resume_offset(1, 102).unwrap(), Some(43));
        assert!(
            !db.record_telegram_update(1, 42, 102, Some("duplicate"))
                .unwrap()
        );
        assert_eq!(
            db.next_telegram_action(1).unwrap(),
            Some((42, "first".into()))
        );
        assert_eq!(db.next_telegram_action(2).unwrap(), None);
        db.finish_telegram_action(1, 42).unwrap();
        assert_eq!(db.next_telegram_action(1).unwrap(), None);
        assert!(db.telegram_update_seen(1, 42).unwrap());
        assert_eq!(
            db.telegram_resume_offset(1, DAY_SECONDS + 101).unwrap(),
            None
        );
        assert!(db.telegram_update_seen(2, 42).unwrap());
    }
}
