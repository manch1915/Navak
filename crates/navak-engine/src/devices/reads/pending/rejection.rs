//! Authenticated list-card receipts, rejection and staged one-time permission decisions.
use super::*;
mod outgoing;
mod permission;
use navak_remote::{RemoteCaller, TokenHash};
use navak_store::{PhoneCard, PhoneReject, PhoneReview};
use ring::hmac;

#[derive(PartialEq, Serialize)]
pub(super) struct CardAction {
    label: String,
    reference: String,
    ticket: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reject {
    ticket: String,
}

// ACP can put arbitrary display text in a tool name. Rule-defined outbox classes
// can also contain private names. Only standard labels may leave the engine.
fn public_label(kind: Kind, label: &str) -> &str {
    match (kind, label) {
        (
            Kind::Permission,
            "commandExecution"
            | "fileChange"
            | "Bash"
            | "Read"
            | "Write"
            | "Edit"
            | navak_sessions::ACP_EXECUTE_TOOL
            | navak_sessions::ACP_UNCLEAR_TOOL
            | navak_sessions::ACP_UNREADABLE_TOOL,
        )
        | (
            Kind::Outbox,
            "safe"
            | "unknown"
            | "git_push"
            | "pull_request"
            | "publish"
            | "deploy"
            | "message"
            | "post"
            | "comment"
            | navak_store::PREVIEW_LAUNCH_CLASS
            | navak_store::PREVIEW_LOG_CLASS
            | navak_core::outbox::ARTIFACT_PUBLISH_CLASS,
        ) => label,
        _ => "",
    }
}

fn signature(
    source: &Source,
    caller: &RemoteCaller,
    credential: TokenHash,
    key: Key,
    review: &PhoneReview,
    expires: i64,
) -> navak_store::Result<(hmac::Key, Vec<u8>)> {
    let secret = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, &source.cursor_key),
        b"skiff/phone.reject/v1",
    );
    let signing = hmac::Key::new(hmac::HMAC_SHA256, secret.as_ref());
    let bytes = serde_json::to_vec(&(
        caller.device.as_str(),
        &caller.scopes,
        credential,
        key,
        review.session.as_str(),
        &review.path,
        &review.title,
        &review.identity,
        review.revision,
        &review.label,
        masked(&source.masking, &review.title, 256),
        masked(&source.masking, public_label(key.1, &review.label), 96),
        source.masking.known().generation(),
        expires,
    ))
    .map_err(|_| navak_store::Error::PhoneTargetChanged)?;
    Ok((signing, bytes))
}

struct Ticket<'a> {
    cursor: &'a str,
    key: Key,
    expires: i64,
    tag: Vec<u8>,
}

impl<'a> Ticket<'a> {
    fn parse(source: &Source, text: &'a str) -> Result<Self, ReadError> {
        let mut parts = text.split('.');
        let cursor = parts.next().ok_or(ReadError::Invalid)?;
        let key = unseal(source, cursor)?;
        let expires = parts
            .next()
            .ok_or(ReadError::Invalid)?
            .parse()
            .map_err(|_| ReadError::Invalid)?;
        let tag = URL_SAFE_NO_PAD
            .decode(parts.next().ok_or(ReadError::Invalid)?)
            .map_err(|_| ReadError::Invalid)?;
        if parts.next().is_some() || tag.len() != 32 {
            return Err(ReadError::Invalid);
        }
        Ok(Self {
            cursor,
            key,
            expires,
            tag,
        })
    }
}

fn reference(signing: &hmac::Key, review: &PhoneReview) -> String {
    let mut mac = hmac::Context::with_key(signing);
    mac.update(b"card-reference\0");
    mac.update(review.identity.as_bytes());
    let tag = mac.sign();
    URL_SAFE_NO_PAD.encode(&tag.as_ref()[..9])
}

fn store_error(e: navak_store::Error) -> ReadError {
    match e {
        navak_store::Error::PhoneUnauthorized => ReadError::Unauthorized,
        navak_store::Error::PhoneForbidden => ReadError::Forbidden,
        navak_store::Error::PhoneTargetChanged => ReadError::Stale,
        _ => ReadError::Unavailable,
    }
}

impl Devices {
    fn card(&self, key: Key) -> Result<PhoneCard, ReadError> {
        match key.1 {
            Kind::Permission => self
                .sender
                .as_ref()
                .and_then(|m| m.phone_permission(key.2))
                .ok_or(ReadError::Stale),
            Kind::Outbox => Ok(PhoneCard::Outbox(key.2)),
        }
    }

    pub(super) fn attach_rejection(
        &self,
        source: &Source,
        item: &mut Item,
        caller: &RemoteCaller,
        credential: TokenHash,
    ) -> Result<(), ReadError> {
        let key = item.key();
        let Ok(card) = self.card(key) else {
            return Ok(());
        };
        let review = self
            .store
            .call_blocking(move |db| db.phone_review(&card))
            .map_err(store_error)?;
        let folders = navak_sessions::folders::FolderCache::system();
        let _held = hold_visible_folder(&folders, &review.path).ok_or(ReadError::Stale)?;
        if review.session != item.session
            || masked(&source.masking, &review.title, 256) != item.title
        {
            return Err(ReadError::Stale);
        }
        let expires = jiff::Timestamp::now().as_millisecond() + 120_000;
        let (signing, bytes) =
            signature(source, caller, credential, key, &review, expires).map_err(store_error)?;
        let tag = hmac::sign(&signing, &bytes);
        item.action = Some(CardAction {
            label: masked(&source.masking, public_label(key.1, &review.label), 96),
            reference: reference(&signing, &review),
            ticket: format!(
                "{}.{}.{}",
                seal(source, key)?,
                expires,
                URL_SAFE_NO_PAD.encode(tag.as_ref())
            ),
        });
        Ok(())
    }

    pub(crate) async fn reject_card(
        &self,
        token: String,
        body: hyper::body::Bytes,
        connection: Arc<ReadConnection>,
    ) -> Result<bool, ReadError> {
        let devices = self.clone();
        let proof = tokio::task::spawn_blocking(move || -> Result<_, ReadError> {
            let (caller, source) =
                devices.begin_projection(&token, &connection, Scope::Approve, |caller| {
                    devices.gate.authorize_phone_reject(caller)
                })?;
            let source = source.clone();
            let req: Reject = params(&body)?;
            let Ticket {
                key, expires, tag, ..
            } = Ticket::parse(&source, &req.ticket)?;
            let card = devices.card(key)?;
            let credential = TokenHash::of(&token);
            Ok(PhoneReject {
                device: caller.device.clone(),
                scopes: caller.scopes.clone(),
                credential,
                idle_limit: devices.gate.idle_limit(),
                card,
                check: Box::new(move |review| {
                    let held = hold_visible_folder(
                        &navak_sessions::folders::FolderCache::system(),
                        &review.path,
                    )
                    .ok_or(navak_store::Error::PhoneTargetChanged)?;
                    let (signing, bytes) =
                        signature(&source, &caller, credential, key, review, expires)?;
                    hmac::verify(&signing, &bytes, &tag)
                        .map_err(|_| navak_store::Error::PhoneTargetChanged)?;
                    if jiff::Timestamp::now().as_millisecond() >= expires {
                        return Err(navak_store::Error::PhoneTargetChanged);
                    }
                    Ok((Box::new(held), reference(&signing, review)))
                }),
            })
        })
        .await
        .map_err(|_| ReadError::Unavailable)??;
        match proof.card {
            PhoneCard::Permission(..) => match self
                .sender
                .as_ref()
                .ok_or(ReadError::Unavailable)?
                .deny_phone_request(proof)
                .await
            {
                Ok(()) => Ok(true),
                Err(navak_sessions::Error::PhoneDeliveryUnconfirmed) => Ok(false),
                Err(
                    navak_sessions::Error::RequestNotOpen(_) | navak_sessions::Error::Deleted(_),
                ) => Err(ReadError::Stale),
                Err(navak_sessions::Error::Store(e)) => Err(store_error(e)),
                Err(_) => Err(ReadError::Unavailable),
            },
            PhoneCard::Outbox(_) => {
                let outbox = self.outbox.clone().ok_or(ReadError::Unavailable)?;
                let store = self.store.clone();
                tokio::spawn(async move {
                    let entry = store
                        .call(move |db| db.reject_phone_outbox(proof))
                        .await
                        .map_err(store_error)?;
                    outbox.phone_rejected(entry);
                    Ok(true)
                })
                .await
                .map_err(|_| ReadError::Unavailable)?
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_rejection_keeps_custom_tool_titles_and_rule_names_private() {
        assert_eq!(public_label(Kind::Permission, "Read fixture-client-42"), "");
        assert_eq!(public_label(Kind::Outbox, "fixture-client-42"), "");
        assert_eq!(public_label(Kind::Permission, "fileChange"), "fileChange");
        assert_eq!(public_label(Kind::Outbox, "message"), "message");
    }
}
