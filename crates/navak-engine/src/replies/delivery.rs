//! Routes for an approved reply. Only the native Telegram route carries a pairing grant.

use super::{Replies, ReplyRun, RpcError, Sensitive, SessionId, transport};
use navak_outbox::{Action, Class, Context, Request, Subject};
use navak_pipeline::{ChannelError, DeliveryChannel, FoundMessage, LookupQuery, SendOutcome};
use navak_store::TelegramOwnerLink;
use navak_telegram::{OwnerSendError, OwnerSendPermit, ServiceHandle};
use std::sync::Arc;
use tokio::sync::watch;

#[derive(Clone)]
pub(super) struct OwnerChannel {
    pub(super) handle: watch::Receiver<Option<ServiceHandle>>,
    pub(super) rules: crate::tool_rules::ToolRules,
}

pub(super) enum Prepared {
    Slack(Box<transport::Prepared>),
    OwnerChat {
        link: TelegramOwnerLink,
        body: Sensitive,
        store: navak_store::Store,
        handle: watch::Receiver<Option<ServiceHandle>>,
        permit: OwnerSendPermit,
    },
}

impl Replies {
    pub(super) async fn prepare(
        &self,
        session: &SessionId,
        run: &ReplyRun,
    ) -> Result<Option<Prepared>, RpcError> {
        if run.channel() != "telegram" {
            return match &self.channels {
                Some(channels) => Ok(channels
                    .prepare(session, run)
                    .await?
                    .map(|route| Prepared::Slack(Box::new(route)))),
                None => Ok(None),
            };
        }
        let Some(channel) = self.telegram.as_ref() else {
            return Ok(None);
        };
        let recipient = run.recipient().expose();
        let Some(user) = recipient
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0 && id.to_string() == recipient)
        else {
            return Ok(None);
        };
        if run.thread().is_some() {
            return Ok(None);
        }
        let id = session.clone();
        let (session, link) = self
            .store
            .call(move |db| Ok((db.session(&id)?, db.telegram_owner_link(user)?)))
            .await
            .map_err(crate::handler::store_error)?;
        let Some(link) = link else { return Ok(None) };
        let args = serde_json::Map::from_iter([
            ("chat_id".to_owned(), serde_json::json!(user)),
            ("text".to_owned(), serde_json::json!(run.text().expose())),
        ]);
        let rules = channel.rules.clone();
        let permit: OwnerSendPermit = Arc::new(move |dispatch| {
            rules.with_policy(|policy| {
                let decision = policy.decide(&Request {
                    context: Context {
                        agent: session.agent.as_str(),
                        project: Some(&session.cwd),
                        session: Some(session.id.as_str()),
                        now: super::now_ms() / 1000,
                    },
                    subject: Subject::Tool {
                        tool: "telegram.send_message",
                        arguments: Some(&args),
                        class: Some(&Class::Message),
                    },
                });
                if decision.action != Action::Deny {
                    dispatch();
                }
            });
        });
        let mut allowed = false;
        permit(&mut || allowed = true);
        if !allowed {
            return Err(RpcError::bad_request(
                "the rules do not allow this Telegram reply",
            ));
        }
        Ok(Some(Prepared::OwnerChat {
            link,
            body: run.text().clone(),
            store: self.store.clone(),
            handle: channel.handle.clone(),
            permit,
        }))
    }
}

impl Prepared {
    pub(super) fn owner_link(&self) -> Option<TelegramOwnerLink> {
        match self {
            Self::Slack(_) => None,
            Self::OwnerChat { link, .. } => Some(link.clone()),
        }
    }

    pub(super) fn pin(&self) -> String {
        match self {
            Self::Slack(route) => route.pin(),
            Self::OwnerChat { link, .. } => link.reply_pin(),
        }
    }

    pub(super) fn recipient_card(&self) -> String {
        match self {
            Self::Slack(route) => route.recipient_card(),
            Self::OwnerChat { link, .. } => link.recipient_card(),
        }
    }

    pub(super) async fn send(
        &self,
        entry: &str,
        revision: u32,
    ) -> Result<Option<String>, SendOutcome> {
        match self {
            Self::Slack(route) => route.send().await,
            Self::OwnerChat {
                link,
                handle,
                body,
                permit,
                store,
            } => {
                // During engine restart the outbox starts before the optional bot is ready.
                let mut handle = handle.clone();
                let ready = tokio::time::timeout(
                    std::time::Duration::from_secs(15),
                    handle.wait_for(Option::is_some),
                )
                .await
                .map_err(|_| SendOutcome::NotSent)?
                .map_err(|_| SendOutcome::NotSent)?
                .as_ref()
                .cloned()
                .ok_or(SendOutcome::NotSent)?;
                let entry = entry.to_owned();
                let db = store.clone();
                let route = link.clone();
                let policy = Arc::clone(permit);
                let gate: OwnerSendPermit = Arc::new(move |send| {
                    let route = route.clone();
                    let entry = entry.clone();
                    if matches!(
                        db.call_blocking(
                            move |db| db.telegram_reply_dispatch(&route, &entry, revision)
                        ),
                        Ok(true)
                    ) {
                        policy(send);
                    }
                });
                ready
                    .send_approved_owner_text(
                        link.bot,
                        link.user,
                        &link.link_id,
                        body.expose(),
                        gate,
                    )
                    .await
                    .map(|id| Some(id.to_string()))
                    .map_err(|error| match error {
                        OwnerSendError::NotSent => SendOutcome::NotSent,
                        OwnerSendError::Unknown => SendOutcome::Unknown,
                    })
            }
        }
    }
}

impl DeliveryChannel for Prepared {
    fn find_sent(&self, query: &LookupQuery<'_>) -> Result<Vec<FoundMessage>, ChannelError> {
        match self {
            Self::Slack(route) => route.find_sent(query),
            // The Bot API confirms a send but has no history method for a private chat.
            Self::OwnerChat { .. } => Err(ChannelError::Unavailable),
        }
    }
}
