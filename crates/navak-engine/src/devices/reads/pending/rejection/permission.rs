//! Issue purpose-bound receipts for a single, fully displayed actor request.
use super::*;
use navak_core::{model::AgentKind, request::RequestId};
use navak_store::{Error as StoreError, PhoneDecision};
use serde_json::{Value, json};

use navak_remote::PermissionStep;

#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    Confirm,
    Allow,
}

impl Purpose {
    fn prefix(self) -> &'static str {
        match self {
            Self::Confirm => "r1.",
            Self::Allow => "a1.",
        }
    }

    fn key(self, source: &Source) -> hmac::Key {
        let domain: &[u8] = match self {
            Self::Confirm => b"skiff/phone.permission.confirm/v1",
            Self::Allow => b"skiff/phone.permission.allow-once/v1",
        };
        let root = hmac::Key::new(hmac::HMAC_SHA256, &source.cursor_key);
        hmac::Key::new(hmac::HMAC_SHA256, hmac::sign(&root, domain).as_ref())
    }
}

mod inspection;

fn displayable(masking: &Masking, tool: &str, value: &Value, input: &str) -> bool {
    fn clear(masking: &Masking, text: &str) -> bool {
        !text.chars().any(|c| matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            && masking.outbound(text).1 == 0
    }
    fn decoded(masking: &Masking, value: &Value) -> bool {
        match value {
            Value::String(s) => clear(masking, s),
            Value::Object(fields) => fields
                .iter()
                .all(|(key, v)| clear(masking, key) && decoded(masking, v)),
            Value::Array(values) => values.iter().all(|v| decoded(masking, v)),
            _ => true,
        }
    }
    masking.redactor().is_some()
        && input.len() <= 64 * 1024
        && clear(masking, tool)
        && clear(masking, input)
        && decoded(masking, value)
}

// ASCII JSON escapes preserve the exact Unicode scalars and their logical
// order without invoking the browser's bidirectional text algorithm.
fn display_json(json: &str) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() {
            text.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                // Writing to String is infallible.
                let _ = write!(text, "\\u{unit:04x}");
            }
        }
    }
    text
}

enum Prepared {
    Preview(Box<dyn FnOnce() -> Result<Vec<u8>, ReadError> + Send>),
    Decide(Box<PhoneReject>, PhoneDecision),
}

impl Devices {
    pub(crate) async fn permission_card(
        &self,
        token: String,
        body: hyper::body::Bytes,
        connection: Arc<ReadConnection>,
        step: PermissionStep,
    ) -> Result<Vec<u8>, ReadError> {
        let devices = self.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            devices.prepare_permission(&token, &body, &connection, step)
        })
        .await
        .map_err(|_| ReadError::Unavailable)??;
        match prepared {
            Prepared::Preview(release) => tokio::task::spawn_blocking(release)
                .await
                .map_err(|_| ReadError::Unavailable)?,
            Prepared::Decide(proof, decision) => {
                match self
                    .sender
                    .as_ref()
                    .ok_or(ReadError::Unavailable)?
                    .decide_phone_request(*proof, decision)
                    .await
                {
                    Ok(()) => Ok(br#"{"allowed_once":true}"#.to_vec()),
                    Err(navak_sessions::Error::PhoneDeliveryUnconfirmed) => {
                        Ok(br#"{"allowed_once":true,"delivery":"unconfirmed"}"#.to_vec())
                    }
                    Err(navak_sessions::Error::Store(e)) => Err(store_error(e)),
                    Err(
                        navak_sessions::Error::RequestNotOpen(_)
                        | navak_sessions::Error::Deleted(_),
                    ) => Err(ReadError::Stale),
                    Err(_) => Err(ReadError::Unavailable),
                }
            }
        }
    }

    fn prepare_permission(
        &self,
        token: &str,
        body: &[u8],
        connection: &ReadConnection,
        step: PermissionStep,
    ) -> Result<Prepared, ReadError> {
        let (caller, source) = self.begin_projection(token, connection, Scope::Approve, |c| {
            self.gate.authorize_phone_permission(c, step)
        })?;
        let req: Reject = params(body)?;
        let purpose = match step {
            PermissionStep::Review => None,
            PermissionStep::Confirm => Some(Purpose::Confirm),
            PermissionStep::Allow => Some(Purpose::Allow),
        };
        let raw = match purpose {
            Some(p) => req
                .ticket
                .strip_prefix(p.prefix())
                .ok_or(ReadError::Stale)?,
            None => req.ticket.as_str(),
        };
        let ticket = Ticket::parse(source, raw).map_err(|_| ReadError::Stale)?;
        let expires = ticket.expires;
        if expires <= jiff::Timestamp::now().as_millisecond() {
            return Err(ReadError::Stale);
        }
        let key = ticket.key;
        let card = self.card(key)?;
        let PhoneCard::Permission(session, id, tool) = &card else {
            return Err(ReadError::DesktopReview);
        };
        let manager = self.sender.clone().ok_or(ReadError::Unavailable)?;
        let generation = source.masking.known().generation();
        let review_card = card.clone();
        let row = self
            .store
            .call_blocking(move |db| db.phone_review(&review_card))
            .map_err(store_error)?;
        let credential = TokenHash::of(token);
        let (signing, bytes) =
            signature(source, &caller, credential, key, &row, expires).map_err(store_error)?;
        let base = hmac::sign(&signing, &bytes);
        if purpose.is_none() {
            hmac::verify(&signing, &bytes, &ticket.tag).map_err(|_| ReadError::Stale)?;
        }
        let id = RequestId(id.clone());
        let (agent, value) = manager
            .phone_approval_input(&id)
            .ok_or(ReadError::DesktopReview)?;
        let input = serde_json::to_string(value.as_ref()).map_err(|_| ReadError::DesktopReview)?;
        // The stage HMAC includes the list binding (device, credentials, scope,
        // session, folder, identity, generation and expiry) and exact actor input.
        if input.len() > 64 * 1024 {
            return Err(ReadError::DesktopReview);
        }
        let inspected = inspection::review(
            self.permission_gate
                .as_ref()
                .ok_or(ReadError::DesktopReview)?,
            session,
            &row,
            agent,
            tool,
            &value,
        )
        .ok_or(ReadError::DesktopReview)?;
        let confirmation = inspected.confirmation;
        let pins = Arc::new(inspected.pins);
        let objects = pins.objects().ok_or(ReadError::DesktopReview)?;
        let material = serde_json::to_vec(&(
            base.as_ref(),
            agent,
            confirmation,
            &input,
            &row.cwd,
            inspected.policy.revision.as_bytes(),
            &objects,
        ))
        .map_err(|_| ReadError::Unavailable)?;
        if let Some(p) = purpose {
            hmac::verify(&p.key(source), &material, &ticket.tag).map_err(|_| ReadError::Stale)?;
        }
        let shown = display_json(&input);
        if shown.len() > 64 * 1024
            || source.masking.outbound(&shown).1 != 0
            || !displayable(&source.masking, tool, &value, &input)
        {
            return Err(ReadError::DesktopReview);
        }
        if step == PermissionStep::Confirm && confirmation != "twice" {
            return Err(ReadError::Stale);
        }
        let next = if step == PermissionStep::Review && confirmation == "twice" {
            Purpose::Confirm
        } else {
            Purpose::Allow
        };
        let tag = hmac::sign(&next.key(source), &material);
        let next_ticket = format!(
            "{}{}.{}.{}",
            next.prefix(),
            ticket.cursor,
            expires,
            URL_SAFE_NO_PAD.encode(tag.as_ref())
        );
        let source = Arc::clone(source);
        let known = source.masking.known().clone();
        let session = session.clone();
        let tool = tool.clone();
        let policy = Arc::new(inspected.policy);
        let checked_policy = policy.clone();
        let session_cwd = row.cwd;
        let check_pins = pins.clone();
        let proof = PhoneReject {
            device: caller.device.clone(),
            scopes: caller.scopes.clone(),
            credential,
            idle_limit: self.gate.idle_limit(),
            card,
            check: Box::new(move |row| {
                if row.cwd != session_cwd {
                    return Err(StoreError::PhoneTargetChanged);
                }
                let (signing, bytes) = signature(&source, &caller, credential, key, row, expires)?;
                hmac::verify(&signing, &bytes, base.as_ref())
                    .map_err(|_| StoreError::PhoneTargetChanged)?;
                if !manager.request_is_pending(&session, &id)
                    || jiff::Timestamp::now().as_millisecond() >= expires
                    || source.masking.known().generation() != generation
                {
                    return Err(StoreError::PhoneTargetChanged);
                }
                let mut current = false;
                checked_policy.while_current(|| current = true);
                if !current {
                    return Err(StoreError::PhoneTargetChanged);
                }
                Ok((Box::new(check_pins), reference(&signing, row)))
            }),
        };
        if step == PermissionStep::Allow {
            let decision = PhoneDecision::AllowOnce {
                while_permitted: Box::new(move |commit| {
                    policy.while_current(|| {
                        if pins.current(&objects) {
                            commit();
                        }
                    })
                }),
                masks: known,
                generation,
                expires,
            };
            return Ok(Prepared::Decide(Box::new(proof), decision));
        }
        let reference = self
            .store
            .call_blocking(move |db| db.inspect_phone_permission(proof))
            .map_err(store_error)?;
        let reply = if step == PermissionStep::Confirm {
            json!({"reference":reference,"ticket":next_ticket})
        } else {
            json!({"reference":reference,"tool":tool,"input":shown,"confirmation":confirmation,"ticket":next_ticket})
        };
        let bytes = serde_json::to_vec(&reply).map_err(|_| ReadError::Unavailable)?;
        Ok(Prepared::Preview(Box::new(move || {
            let mut reply = None;
            policy.while_current(|| {
                if pins.current(&objects) && jiff::Timestamp::now().as_millisecond() < expires {
                    reply = known.at_generation(generation, |_| bytes);
                }
            });
            reply.ok_or(ReadError::Stale)
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_permission_only_displays_complete_public_inputs() {
        let masking = Masking::detached();
        let folder = r"C:\fixture";
        let tool = "commandExecution";
        fn input(cmd: &str, cwd: &str) -> Value {
            json!({"command":cmd, "cwd":cwd, "commandActions":[]})
        }
        let simple = input("echo fixture", folder);
        assert!(displayable(&masking, tool, &simple, &simple.to_string()));
        let multiple = input("echo one\r\necho two", folder);
        assert!(!multiple.to_string().contains('\n'));
        let rtl = json!({"path":"folder/שלום","line":"first\nsecond"});
        let ascii = display_json(&rtl.to_string());
        assert!(ascii.is_ascii());
        assert_eq!(serde_json::from_str::<Value>(&ascii).unwrap(), rtl);
        let secret = "private\\fixture";
        masking.learn(secret);
        let escaped = input("echo fixture", secret);
        assert!(!escaped.to_string().contains(secret));
        assert!(!displayable(&masking, tool, &escaped, &escaped.to_string()));
        let large = input(&"a".repeat(65536), folder);
        assert!(!displayable(&masking, tool, &large, &large.to_string()));
        assert!(!displayable(
            &Masking::without_rules(),
            tool,
            &simple,
            &simple.to_string()
        ));
    }
}
