//! Storage ports for one authenticated bot. No database error includes a payload.

use navak_store::{Db, Store, TelegramButton, TelegramClaim};
use navak_telegram::{
    ButtonAction, ButtonKey, ButtonRecord, ButtonStore, Claim, Commit, Owner, PendingAction,
    StatePort, StoreError, UpdateStore, WallClock,
};

#[derive(Clone)]
pub(super) struct BotStore {
    pub(super) db: Store,
    pub(super) bot: i64,
}

impl BotStore {
    fn call<R: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Db, i64) -> navak_store::Result<R> + Send + 'static,
    ) -> Result<R, StoreError> {
        let bot = self.bot;
        let call = || self.db.call_blocking(move |db| work(db, bot));
        let multithreaded = tokio::runtime::Handle::try_current().is_ok_and(|handle| {
            handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        });
        let result = if multithreaded {
            tokio::task::block_in_place(call)
        } else {
            call()
        };
        result.map_err(|_| StoreError::new("Telegram database operation failed"))
    }
}

impl UpdateStore for BotStore {
    fn resume_offset(&mut self) -> Result<Option<i64>, StoreError> {
        self.call(|db, bot| db.telegram_resume_offset(bot, WallClock::system().now()))
    }

    fn is_committed(&mut self, id: i64) -> Result<bool, StoreError> {
        self.call(move |db, bot| db.telegram_update_seen(bot, id))
    }

    fn commit(&mut self, id: i64, pending: Option<&PendingAction>) -> Result<Commit, StoreError> {
        let json = pending
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| StoreError::new("cannot encode Telegram action"))?;
        let route = match pending {
            Some(PendingAction::Owner {
                owner,
                inbound: navak_telegram::Inbound::Text { reply_to, date, .. },
            }) => Some((*owner, *reply_to, *date)),
            _ => None,
        };
        let inserted = self.call(move |db, bot| {
            let now = WallClock::system().now();
            match (route, json.as_deref()) {
                (Some((owner, reply, date)), Some(body)) => db.record_telegram_text(
                    bot,
                    id,
                    (now, date),
                    body,
                    (owner.user_id, owner.chat_id),
                    reply,
                ),
                (_, body) => db.record_telegram_update(bot, id, now, body),
            }
        })?;
        Ok(if inserted {
            Commit::New
        } else {
            Commit::Duplicate
        })
    }

    fn next_pending(&mut self) -> Result<Option<(i64, PendingAction)>, StoreError> {
        self.call(|db, bot| db.next_telegram_action(bot))?
            .map(|(id, json)| serde_json::from_str(&json).map(|action| (id, action)))
            .transpose()
            .map_err(|_| StoreError::new("invalid pending Telegram action"))
    }

    fn finish(&mut self, id: i64) -> Result<(), StoreError> {
        self.call(move |db, bot| db.finish_telegram_action(bot, id))
    }
}

impl StatePort for BotStore {
    fn owner_link_matches(&self, bot: i64, user: i64, link_id: &str) -> Result<bool, StoreError> {
        if self.bot != bot {
            return Ok(false);
        }
        let link_id = link_id.to_owned();
        self.call(move |db, bot| {
            Ok(db
                .telegram_owner_link(user)?
                .is_some_and(|link| link.bot == bot && link.link_id == link_id))
        })
    }

    fn voice_edit_prompt(
        &self,
        owner: Owner,
        message: i64,
        remaining: Option<std::time::Duration>,
    ) -> Result<bool, StoreError> {
        self.call(move |db, bot| {
            let until = remaining.map(|d| {
                WallClock::system()
                    .now()
                    .saturating_add(i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
                    .saturating_add(1)
            });
            db.telegram_voice_edit_prompt(bot, (owner.user_id, owner.chat_id), message, until)
        })
    }
    fn selected_session(&self, owner: Owner) -> Result<Option<String>, StoreError> {
        self.call(move |db, bot| db.telegram_selected_session(bot, owner.user_id, owner.chat_id))
    }
    fn select_session(&self, owner: Owner, session: Option<&str>) -> Result<(), StoreError> {
        let session = session.map(str::to_owned);
        self.call(move |db, bot| {
            db.select_telegram_session(bot, owner.user_id, owner.chat_id, session.as_deref())
        })
    }
    fn text_target(
        &self,
        owner: Owner,
        id: i64,
        _: Option<i64>,
    ) -> Result<Option<String>, StoreError> {
        self.call(move |db, bot| db.telegram_text_target(bot, id, owner.user_id, owner.chat_id))
    }
    fn remember_message(
        &self,
        owner: Owner,
        message: i64,
        session: &str,
    ) -> Result<(), StoreError> {
        let session = session.to_owned();
        self.call(move |db, bot| {
            db.remember_telegram_reply_route(bot, owner.user_id, owner.chat_id, message, &session)
        })
    }
    fn load_owner(&self) -> Result<Option<Owner>, StoreError> {
        Ok(self
            .call(|db, bot| db.telegram_owner(bot))?
            .map(|(user_id, chat_id)| Owner { user_id, chat_id }))
    }

    fn save_owner(&self, owner: Owner) -> Result<(), StoreError> {
        self.call(move |db, bot| db.set_telegram_owner(bot, owner.user_id, owner.chat_id))
    }

    fn clear_owner(&self) -> Result<(), StoreError> {
        self.call(|db, bot| db.clear_telegram_owner(bot))
    }

    fn remember_prompt(
        &self,
        generation: Option<u64>,
        chat: i64,
        message: i64,
    ) -> Result<(), StoreError> {
        self.call(move |db, bot| db.remember_telegram_prompt(bot, generation, chat, message))
    }

    fn forget_prompt(&self, chat: i64, message: i64) -> Result<(), StoreError> {
        self.call(move |db, bot| db.forget_telegram_prompt(bot, chat, message))
    }

    fn earlier_prompts(
        &self,
        generation: u64,
        after: Option<(i64, i64)>,
        limit: u32,
    ) -> Result<Vec<(i64, i64)>, StoreError> {
        self.call(move |db, bot| db.earlier_telegram_prompts(bot, generation, after, limit))
    }
}

impl ButtonStore<ButtonAction> for BotStore {
    fn insert(
        &mut self,
        key: ButtonKey,
        record: ButtonRecord<ButtonAction>,
    ) -> Result<(), StoreError> {
        let row = TelegramButton {
            action_json: serde_json::to_string(&record.action)
                .map_err(|_| StoreError::new("cannot encode Telegram button"))?,
            chat_id: record.chat_id,
            generation: record.generation,
            expires_at_ms: record.expires_at_ms,
        };
        let key = key.to_callback_data();
        self.call(move |db, bot| db.insert_telegram_button(bot, &key, &row))
    }

    fn claim(&mut self, key: &ButtonKey) -> Result<Claim<ButtonAction>, StoreError> {
        self.claim_in(key, None)
    }

    fn claim_press(
        &mut self,
        key: &ButtonKey,
        chat: i64,
        generation: u64,
        elapsed: u64,
    ) -> Result<Claim<ButtonAction>, StoreError> {
        self.claim_in(key, Some((chat, generation, elapsed)))
    }

    fn purge(&mut self, generation: u64, now_ms: u64) -> Result<(), StoreError> {
        self.call(move |db, bot| db.purge_telegram_buttons(bot, generation, now_ms))
    }
}

impl BotStore {
    fn claim_in(
        &self,
        key: &ButtonKey,
        context: Option<(i64, u64, u64)>,
    ) -> Result<Claim<ButtonAction>, StoreError> {
        let key = key.to_callback_data();
        Ok(
            match self.call(move |db, bot| {
                db.claim_telegram_press(bot, &key, context, |json| {
                    match serde_json::from_str::<ButtonAction>(json).ok()? {
                        ButtonAction::PickSession { session_id } => Some(session_id),
                        _ => None,
                    }
                })
            })? {
                TelegramClaim::Missing => Claim::Unknown,
                TelegramClaim::Used => Claim::AlreadyUsed,
                TelegramClaim::Fresh(row) => Claim::Claimed(ButtonRecord {
                    action: serde_json::from_str(&row.action_json)
                        .map_err(|_| StoreError::new("invalid Telegram button"))?,
                    chat_id: row.chat_id,
                    generation: row.generation,
                    expires_at_ms: row.expires_at_ms,
                }),
            },
        )
    }
}
