//! The Slack thread adapter. Tool names and argument positions are part of its contract.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use navak_core::mcp::ServerName;
use navak_core::model::{Session, SessionId};
use navak_ipc::RpcError;
use navak_mcp::{ApprovedCall, ApprovedError, CallToolResult, Gateway, PinnedTool};
use navak_outbox::{Action, Class, Context, McpCall, Request, Subject, ToolHints};
use navak_pipeline::{
    ChannelError, DeliveryChannel, FoundMessage, LookupQuery, ReplyRun, SendOutcome,
};
use navak_store::Store;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::tool_rules::ToolRules;

const SEND: &str = "slack_reply_to_thread";
const READ: &str = "slack_get_thread_replies";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelFile {
    slack: Route,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    server: ServerName,
    owner_user_id: String,
}

#[derive(Clone)]
pub(super) struct Channels {
    file: PathBuf,
    gateway: Arc<Gateway>,
    default_profile: String,
    store: Store,
    rules: ToolRules,
    timeout: Duration,
}

impl Channels {
    pub(super) fn new(
        dir: &Path,
        gateway: Arc<Gateway>,
        profile: &str,
        store: Store,
        rules: ToolRules,
        timeout: Duration,
    ) -> Self {
        Self {
            file: dir.join("pipelines").join("channels.toml"),
            gateway,
            store,
            rules,
            timeout,
            default_profile: profile.to_owned(),
        }
    }

    async fn session(&self, id: &SessionId) -> Result<Session, RpcError> {
        let id = id.clone();
        self.store
            .call(move |db| db.session(&id))
            .await
            .map_err(crate::handler::store_error)
    }

    fn profile<'a>(&'a self, session: &'a Session) -> &'a str {
        session
            .mcp_profile
            .as_deref()
            .unwrap_or(&self.default_profile)
    }

    pub(super) async fn prepare(
        &self,
        id: &SessionId,
        run: &ReplyRun,
    ) -> Result<Option<Prepared>, RpcError> {
        if run.channel() != "slack" {
            return Ok(None);
        }
        let raw = match tokio::fs::read_to_string(&self.file).await {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(RpcError::bad_request("cannot read pipelines/channels.toml")),
        };
        let route = toml::from_str::<ChannelFile>(&raw)
            .map_err(|_| RpcError::bad_request("invalid Slack channel in pipelines/channels.toml"))?
            .slack;
        let recipient = run.recipient().expose();
        let thread = run.thread().unwrap_or_default();
        if !slack_id(recipient, b"CDG")
            || !slack_id(&route.owner_user_id, b"UW")
            || timestamp(thread).is_none()
        {
            return Err(RpcError::bad_request(
                "a Slack reply needs a conversation ID, thread timestamp and sending user ID",
            ));
        }
        let session = self.session(id).await?;
        let profile = self.profile(&session).to_owned();
        let read_args = Map::from_iter([
            ("channel_id".into(), json!(recipient)),
            ("thread_ts".into(), json!(thread)),
        ]);
        let mut send_args = read_args.clone();
        send_args.insert("text".into(), json!(run.text().expose()));
        let pin = |tool| {
            self.gateway
                .pin_tool(&id.0, &profile, &route.server, tool, self.timeout)
        };
        let (send_pin, read_pin) = tokio::try_join!(pin(SEND), pin(READ)).map_err(|_| {
            RpcError::bad_request("the profile or tools of the reply channel are unavailable")
        })?;
        if !send_pin.binds_secret("SLACK_BOT_TOKEN", "Authorization")
            || !read_pin.binds_secret("SLACK_BOT_TOKEN", "Authorization")
        {
            return Err(RpcError::bad_request(
                "configure the Slack connection's credential in Navak before approving a reply",
            ));
        }
        for (tool, args, hints) in [
            (SEND, &send_args, send_pin.hints),
            (READ, &read_args, read_pin.hints),
        ] {
            let mut permitted = false;
            self.with_permission(&session, &route.server, tool, args, hints, &mut || {
                permitted = true
            });
            if !permitted {
                return Err(RpcError::bad_request(
                    "the rules do not allow this reply channel",
                ));
            }
        }
        if !send_pin
            .fingerprint
            .split_once('.')
            .zip(read_pin.fingerprint.split_once('.'))
            .is_some_and(|((send_server, _), (read_server, _))| send_server == read_server)
        {
            return Err(RpcError::bad_request(
                "the reply server changed during approval",
            ));
        }
        Ok(Some(Prepared {
            channels: self.clone(),
            session: id.clone(),
            profile,
            route,
            send_pin,
            read_pin,
            send_args,
            read_args,
        }))
    }

    fn with_permission(
        &self,
        session: &Session,
        server: &ServerName,
        tool: &str,
        args: &Map<String, Value>,
        hints: ToolHints,
        apply: &mut dyn FnMut(),
    ) {
        let Some(classifier) = self.rules.mcp() else {
            return;
        };
        let call = McpCall {
            server: server.as_str(),
            tool,
            arguments: Some(args),
            hints,
        };
        let verdict = classifier.classify(&call);
        let class = verdict.class();
        if !matches!((tool, class), (SEND, Class::Message) | (READ, Class::Safe)) {
            return;
        }
        self.rules.with_policy(|policy| {
            let decision = policy.decide(&Request {
                context: Context {
                    agent: session.agent.as_str(),
                    project: Some(&session.cwd),
                    session: Some(&session.id.0),
                    now: super::now_ms() / 1000,
                },
                subject: Subject::Mcp { call, class },
            });
            let permitted = match decision.action {
                Action::Allow => true,
                Action::Deny => false,
                // The person decides the send. Reading has no second approval of its own.
                Action::Ask => tool == SEND || decision.rule.is_none(),
            };
            if permitted {
                apply();
            }
        });
    }
}

pub(super) struct Prepared {
    channels: Channels,
    session: SessionId,
    profile: String,
    route: Route,
    send_pin: PinnedTool,
    read_pin: PinnedTool,
    send_args: Map<String, Value>,
    read_args: Map<String, Value>,
}

impl Prepared {
    pub(super) fn pin(&self) -> String {
        let parts = json!([
            "slack-thread-v1",
            self.session.0,
            self.profile,
            self.route.server,
            self.route.owner_user_id,
            SEND,
            self.send_pin.fingerprint,
            self.send_args,
            READ,
            self.read_pin.fingerprint,
            self.read_args,
        ]);
        format!(
            "{:x}",
            Sha256::digest(navak_core::outbox::canonical_json(&parts).as_bytes())
        )
    }

    pub(super) fn recipient_card(&self) -> String {
        format!(
            "Slack {} / {}\n{} · {} · {} · {} / {}",
            self.read_args["channel_id"].as_str().unwrap_or_default(),
            self.read_args["thread_ts"].as_str().unwrap_or_default(),
            self.route.owner_user_id,
            self.route.server,
            json!(self.profile),
            SEND,
            READ
        )
    }

    async fn call(
        &self,
        tool: &str,
        args: &Map<String, Value>,
        pin: &PinnedTool,
    ) -> Result<CallToolResult, ApprovedError> {
        let session = self
            .channels
            .session(&self.session)
            .await
            .map_err(|_| ApprovedError::ToolChanged("session unavailable"))?;
        if self.channels.profile(&session) != self.profile {
            return Err(ApprovedError::ToolChanged("profile changed"));
        }
        self.channels
            .gateway
            .call_approved_for_profile(
                &self.session.0,
                &self.profile,
                ApprovedCall {
                    server: self.route.server.clone(),
                    tool: tool.to_owned(),
                    arguments: Some(args.clone()),
                    fingerprint: Some(pin.fingerprint.clone()),
                    timeout: self.channels.timeout,
                },
                &|poll| {
                    self.channels.with_permission(
                        &session,
                        &self.route.server,
                        tool,
                        args,
                        pin.hints,
                        poll,
                    )
                },
            )
            .await
    }

    pub(super) async fn send(&self) -> Result<Option<String>, SendOutcome> {
        let result = self
            .call(SEND, &self.send_args, &self.send_pin)
            .await
            .map_err(|e| match e {
                ApprovedError::ToolChanged(_) | ApprovedError::NotSent(_) => SendOutcome::NotSent,
                _ => SendOutcome::Unknown,
            })?;
        let ack = payload(&result).ok_or(SendOutcome::Unknown)?;
        if ack["ok"] != true || ack["channel"] != self.send_args["channel_id"] {
            return Err(SendOutcome::Unknown);
        }
        let id = ack["ts"]
            .as_str()
            .filter(|id| timestamp(id).is_some())
            .ok_or(SendOutcome::Unknown)?;
        Ok(Some(id.to_owned()))
    }
}

impl DeliveryChannel for Prepared {
    fn find_sent(&self, query: &LookupQuery<'_>) -> Result<Vec<FoundMessage>, ChannelError> {
        // The pipeline runs verification on its dedicated spawn_blocking worker.
        let answer = tokio::runtime::Handle::current()
            .block_on(self.call(READ, &self.read_args, &self.read_pin))
            .map_err(|_| ChannelError::Unavailable)?;
        let page = payload(&answer).ok_or(ChannelError::Unavailable)?;
        matches_in(&page, &self.route.owner_user_id, query).ok_or(ChannelError::Unavailable)
    }
}

fn slack_id(id: &str, prefixes: &[u8]) -> bool {
    (2..=64).contains(&id.len())
        && prefixes.contains(&id.as_bytes()[0])
        && id
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn timestamp(ts: &str) -> Option<u64> {
    let (seconds, micros) = ts.split_once('.')?;
    (seconds.len() <= 12
        && seconds.bytes().all(|b| b.is_ascii_digit())
        && micros.len() == 6
        && micros.bytes().all(|b| b.is_ascii_digit()))
    .then(|| seconds.parse().ok())
    .flatten()
}

fn payload(result: &CallToolResult) -> Option<Value> {
    if result.is_error == Some(true) {
        return None;
    }
    let [block] = result.content.as_slice() else {
        return None;
    };
    serde_json::from_str(&block.as_text()?.text).ok()
}

fn matches_in(page: &Value, owner: &str, query: &LookupQuery<'_>) -> Option<Vec<FoundMessage>> {
    if page["ok"] != true
        || page["has_more"] != false
        || page
            .get("is_limited")
            .is_some_and(|flag| flag != &Value::Bool(false))
        || page
            .get("channel")
            .is_some_and(|id| id != query.recipient.expose())
    {
        return None;
    }
    if let Some(metadata) = page.get("response_metadata") {
        let metadata = metadata.as_object()?;
        if let Some(cursor) = metadata.get("next_cursor")
            && !cursor.as_str()?.is_empty()
        {
            return None;
        }
    }
    let thread = query.thread?;
    let rows = page["messages"].as_array()?;
    // conversations.replies includes the root of the requested thread, even with no replies.
    let root = rows.first()?;
    if root["ts"] != thread
        || root.get("thread_ts").is_some_and(|id| id != thread)
        || root
            .get("channel")
            .is_some_and(|id| id != query.recipient.expose())
    {
        return None;
    }
    let replies = rows.get(1..)?;
    if let Some(count) = root.get("reply_count")
        && count.as_u64()? != u64::try_from(replies.len()).ok()?
    {
        return None;
    }
    let mut found = Vec::new();
    for row in replies {
        let id = row["ts"].as_str()?;
        let time = timestamp(id)?;
        if row["thread_ts"] != thread
            || row
                .get("channel")
                .is_some_and(|c| c != query.recipient.expose())
        {
            return None;
        }
        if !(query.since..=query.until).contains(&time) || row["user"].as_str()? != owner {
            continue;
        }
        let text = row["text"].as_str()?;
        if Some(id) == query.sent_id && text != query.text.expose() {
            return None;
        }
        if text == query.text.expose() {
            found.push(FoundMessage {
                message_id: Some(id.to_owned()),
            });
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_pipeline::Sensitive;

    #[test]
    fn a_receipt_needs_a_complete_thread_and_a_matching_author_body_and_timestamp() {
        let to = Sensitive::new("C123".to_owned());
        let text = Sensitive::new("approved".to_owned());
        let query = LookupQuery {
            channel: "slack",
            recipient: &to,
            thread: Some("900.123456"),
            sent_id: Some("1000.123456"),
            text: &text,
            since: 1000,
            until: 1600,
        };
        let page = json!({
            "ok": true, "has_more": false, "messages": [
                {"ts": "900.123456", "reply_count": 1},
                {"ts": "1000.123456", "thread_ts": "900.123456", "user": "UOWNER", "text": "approved"}
            ],
        });
        for (pointer, invalid) in [
            ("/has_more", json!(true)),
            ("/messages/0/reply_count", json!(2)),
            ("/messages/0/ts", json!("901.123456")),
            ("/messages/1/thread_ts", json!("8.123456")),
            ("/messages/1/ts", json!("1000")),
            ("/messages/1/text", json!("changed")),
        ] {
            let mut incomplete = page.clone();
            *incomplete.pointer_mut(pointer).unwrap() = invalid;
            assert_eq!(matches_in(&incomplete, "UOWNER", &query), None);
        }
        let mut other = page.clone();
        other["response_metadata"] = json!({"next_cursor": "more"});
        assert_eq!(matches_in(&other, "UOWNER", &query), None);
        other = page.clone();
        other["messages"][1]["channel"] = json!("COTHER");
        assert_eq!(matches_in(&other, "UOWNER", &query), None);
        other = page.clone();
        other["messages"][1]["ts"] = json!("999.999999");
        assert_eq!(matches_in(&other, "UOWNER", &query), Some(vec![]));
        assert_eq!(matches_in(&page, "UOTHER", &query), Some(vec![]));
        assert_eq!(
            matches_in(&page, "UOWNER", &query),
            Some(vec![FoundMessage {
                message_id: Some("1000.123456".to_owned())
            }])
        );
    }
}
