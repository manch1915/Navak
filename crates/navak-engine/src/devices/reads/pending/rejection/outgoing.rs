//! Review a native owner delivery under the same route pin as the outbox sender.
use super::*;
use navak_remote::PermissionStep;
use navak_store::{Error as StoreError, PhoneDecision};
use serde_json::json;

fn stage_key(signing: &hmac::Key, prefix: &str) -> hmac::Key {
    let domain = format!("skiff/phone.outbox/v1/{prefix}");
    hmac::Key::new(
        hmac::HMAC_SHA256,
        hmac::sign(signing, domain.as_bytes()).as_ref(),
    )
}

fn material(row: &PhoneReview, base: &[u8]) -> navak_store::Result<Vec<u8>> {
    serde_json::to_vec(&(base, &row.outgoing)).map_err(|_| StoreError::PhoneTargetChanged)
}

fn authorize(caller: &RemoteCaller, row: &PhoneReview) -> Result<(), Forbidden> {
    let params = json!({"id":row.identity,"decision":"approve"}).to_string();
    navak_remote::authorize_with(&caller.scopes, "outbox.decide", Some(&params), row)
}

fn displayable(masking: &Masking, value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 16384 && masking.redactor().is_some()
        && masking.outbound(value).1 == 0
        && !value.chars().any(|c| (c.is_control() && c != '\n') ||
            matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
}

enum ResultCard {
    Page(Vec<u8>),
    Approved(Box<navak_core::outbox::OutboxEntry>),
}

impl Devices {
    pub(crate) async fn outgoing_card(
        &self,
        token: String,
        body: hyper::body::Bytes,
        connection: Arc<ReadConnection>,
        step: PermissionStep,
    ) -> Result<Vec<u8>, ReadError> {
        let devices = self.clone();
        let outbox = self.outbox.clone().ok_or(ReadError::Unavailable)?;
        // Finish notifying the queue even if the browser disconnects after the write.
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(move || {
                devices.outgoing_step(&token, &body, &connection, step)
            })
            .await
            .map_err(|_| ReadError::Unavailable)??
            {
                ResultCard::Page(bytes) => Ok(bytes),
                ResultCard::Approved(entry) => {
                    outbox.remote_decided(*entry).await;
                    Ok(br#"{"approved":true}"#.to_vec())
                }
            }
        })
        .await
        .map_err(|_| ReadError::Unavailable)?
    }

    fn outgoing_step(
        &self,
        token: &str,
        body: &[u8],
        connection: &ReadConnection,
        step: PermissionStep,
    ) -> Result<ResultCard, ReadError> {
        let (caller, source) =
            self.begin_projection(token, connection, Scope::Approve, |caller| {
                self.gate.authorize_phone_outgoing(caller, step)
            })?;
        let req: Reject = params(body)?;
        let prefix = match step {
            PermissionStep::Review => "",
            PermissionStep::Confirm => "or1.",
            PermissionStep::Allow => "oa1.",
        };
        let raw = req.ticket.strip_prefix(prefix).ok_or(ReadError::Stale)?;
        let ticket = Ticket::parse(source, raw).map_err(|_| ReadError::Stale)?;
        let key = ticket.key;
        if key.1 != Kind::Outbox {
            return Err(ReadError::DesktopReview);
        }
        let credential = TokenHash::of(token);
        let expires = ticket.expires;
        let generation = source.masking.known().generation();
        let tag = ticket.tag;
        let check_source = source.clone();
        let check_caller = caller.clone();
        let proof = PhoneReject {
            device: caller.device.clone(),
            scopes: caller.scopes.clone(),
            credential,
            idle_limit: self.gate.idle_limit(),
            card: PhoneCard::Outbox(key.2),
            check: Box::new(move |row| {
                let held =
                    hold_visible_folder(&navak_sessions::folders::FolderCache::system(), &row.path)
                        .ok_or(StoreError::PhoneTargetChanged)?;
                let (signing, bytes) =
                    signature(&check_source, &check_caller, credential, key, row, expires)?;
                let verified = if step == PermissionStep::Review {
                    hmac::verify(&signing, &bytes, &tag)
                } else {
                    let base = hmac::sign(&signing, &bytes);
                    hmac::verify(
                        &stage_key(&signing, prefix),
                        &material(row, base.as_ref())?,
                        &tag,
                    )
                };
                verified.map_err(|_| StoreError::PhoneTargetChanged)?;
                if jiff::Timestamp::now().as_millisecond() >= expires
                    || check_source.masking.known().generation() != generation
                {
                    return Err(StoreError::PhoneTargetChanged);
                }
                if step != PermissionStep::Review {
                    authorize(&check_caller, row).map_err(|_| StoreError::PhoneTargetChanged)?;
                }
                Ok((Box::new(held), reference(&signing, row)))
            }),
        };
        let masks = source.masking.known().clone();
        if step == PermissionStep::Allow {
            let decision = PhoneDecision::ApproveOutgoing {
                masks,
                generation,
                expires,
            };
            let entry = self
                .store
                .call_blocking(move |db| db.decide_phone_outbox(proof, decision))
                .map_err(store_error)?;
            return Ok(ResultCard::Approved(Box::new(entry)));
        }
        let (row, reference) = self
            .store
            .call_blocking(move |db| db.inspect_phone_outgoing(proof))
            .map_err(store_error)?;
        let card = row.outgoing.as_ref().ok_or(ReadError::DesktopReview)?;
        authorize(&caller, &row).map_err(|_| ReadError::DesktopReview)?;
        if !displayable(&source.masking, &card.recipient)
            || !displayable(&source.masking, &card.body)
        {
            return Err(ReadError::DesktopReview);
        }
        let (signing, bytes) =
            signature(source, &caller, credential, key, &row, expires).map_err(store_error)?;
        let next = if step == PermissionStep::Review {
            "or1."
        } else {
            "oa1."
        };
        let base = hmac::sign(&signing, &bytes);
        let tag = hmac::sign(
            &stage_key(&signing, next),
            &material(&row, base.as_ref()).map_err(store_error)?,
        );
        let ticket = format!(
            "{next}{}.{expires}.{}",
            ticket.cursor,
            URL_SAFE_NO_PAD.encode(tag.as_ref())
        );
        let reply = if step == PermissionStep::Review {
            json!({"reference":reference,"recipient":card.recipient,"body":card.body,"revision":row.revision,"ticket":ticket})
        } else {
            json!({"reference":reference,"ticket":ticket})
        };
        let bytes = serde_json::to_vec(&reply).map_err(|_| ReadError::Unavailable)?;
        masks
            .at_generation(generation, |_| {
                if jiff::Timestamp::now().as_millisecond() >= expires {
                    Err(ReadError::Stale)
                } else {
                    Ok(ResultCard::Page(bytes))
                }
            })
            .ok_or(ReadError::Stale)?
    }
}
