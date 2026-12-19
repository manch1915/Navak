use super::{Publications, Url};
use navak_artifacts::PublishTarget;
use navak_ipc::{PublicationStatus, RpcError, SecretValue};
use navak_redact::Redactor;
use navak_store::Db;
use navak_win::credential::{self, Secret};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const SETTING: &str = "artifacts.webdav_publication";

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Destination {
    pub(super) url: String,
    pub(super) public_url: Option<String>,
    // Sealed in a card. Rotating even back to the previous address or key invalidates it.
    pub(super) generation: u64,
    slot: Slot,
    // Credential Manager's LastWritten also catches changes made outside this service.
    modified: u64,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Slot {
    address_hash: String,
    nonce: String,
}

impl Slot {
    fn new(url: &str) -> Self {
        Self {
            address_hash: format!("{:x}", Sha256::digest(url.as_bytes())),
            nonce: Uuid::new_v4().to_string(),
        }
    }

    fn target(&self, prefix: &str) -> Result<String, RpcError> {
        if self.address_hash.len() != 64
            || !self.address_hash.bytes().all(|b| b.is_ascii_hexdigit())
            || !Uuid::parse_str(&self.nonce).is_ok_and(|v| v.to_string() == self.nonce)
        {
            return Err(unavailable());
        }
        Ok(format!(
            "{prefix}artifact-publish/{}/{}",
            self.address_hash, self.nonce
        ))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    generation: u64,
    active: Option<Destination>,
    // A new key is journaled here before creation. Switching the active destination and
    // retiring the old slot then takes one SQLite write. Both cleanup operations are idempotent.
    retired: Vec<Slot>,
}

impl State {
    fn load(db: &Db) -> Result<Self, RpcError> {
        match db.setting(SETTING).map_err(|_| unavailable())? {
            Some(s) => serde_json::from_str(&s).map_err(|_| unavailable()),
            None => Ok(Self::default()),
        }
    }

    fn save(&self, db: &mut Db) -> Result<(), RpcError> {
        let json = serde_json::to_string(self).map_err(|_| unavailable())?;
        db.set_setting(SETTING, &json).map_err(|_| unavailable())
    }

    fn cleanup(&mut self, db: &mut Db, prefix: &str) -> Result<(), RpcError> {
        if self.retired.is_empty() {
            return Ok(());
        }
        for slot in &self.retired {
            if self.active.as_ref().is_some_and(|d| &d.slot == slot) {
                return Err(unavailable());
            }
            credential::delete(&slot.target(prefix)?).map_err(|_| unavailable())?;
        }
        self.retired.clear();
        self.save(db)
    }

    fn advance(&mut self) -> Result<u64, RpcError> {
        self.generation = self.generation.checked_add(1).ok_or_else(unavailable)?;
        Ok(self.generation)
    }
}

fn unavailable() -> RpcError {
    RpcError::internal("publication settings unavailable")
}
fn missing() -> RpcError {
    RpcError::conflict("configure a publication destination and credential")
}
fn invalid() -> RpcError {
    RpcError::bad_request("invalid publication address")
}

fn check_text(input: &str, redactor: &Redactor) -> Result<(), RpcError> {
    // Also check the path representation a server would decode. Reject ambiguous escaped
    // separators, double escapes, traversal and controls instead of passing them downstream.
    let mut bytes = input.bytes();
    let mut decoded = Vec::with_capacity(input.len());
    while let Some(b) = bytes.next() {
        if b != b'%' {
            decoded.push(b);
            continue;
        }
        let mut nibble = || {
            bytes
                .next()
                .and_then(|c| (c as char).to_digit(16))
                .ok_or_else(invalid)
        };
        let b = (nibble()? * 16 + nibble()?) as u8;
        if matches!(b, b'/' | b'\\' | b'%' | b'?' | b'#') || b.is_ascii_control() {
            return Err(invalid());
        }
        decoded.push(b);
    }
    let decoded = std::str::from_utf8(&decoded).map_err(|_| invalid())?;
    if decoded.split('/').any(|s| s == "." || s == "..")
        || decoded.chars().any(char::is_control)
        || !redactor.find(input).is_empty()
        || !redactor.find(decoded).is_empty()
    {
        return Err(invalid());
    }
    Ok(())
}

fn base(input: &str, redactor: &Redactor) -> Result<Url, RpcError> {
    (PublishTarget::WebdavPut {
        url: input.to_owned(),
    })
    .validate()
    .map_err(|_| invalid())?;
    check_text(input, redactor)?;
    let mut url = Url::parse(input).map_err(|_| invalid())?;
    if !url.path().ends_with('/') {
        url.path_segments_mut().map_err(|_| invalid())?.push("");
    }
    if url.as_str().len() > 2048 {
        return Err(invalid());
    }
    check_text(url.as_str(), redactor)?;
    Ok(url)
}

pub(super) fn file_url(folder: &str, leaf: &str, redactor: &Redactor) -> Result<String, RpcError> {
    let mut url = base(folder, redactor)?;
    url.path_segments_mut()
        .map_err(|_| invalid())?
        .pop_if_empty()
        .push(leaf);
    if url.as_str().len() > 2048 {
        return Err(invalid());
    }
    check_text(url.as_str(), redactor)?;
    Ok(url.into())
}

impl Publications {
    // Keep the guard in the store job, so disconnecting an IPC caller cannot interrupt a
    // credential rotation or let another settings operation observe it half-completed.
    async fn update<F>(&self, f: F) -> Result<PublicationStatus, RpcError>
    where
        F: FnOnce(&Self, &mut Db, &mut State) -> Result<(), RpcError> + Send + 'static,
    {
        let guard = self.serial.clone().lock_owned().await;
        let this = self.clone();
        self.store
            .call(move |db| {
                let _guard = guard;
                Ok((|| {
                    let mut state = State::load(db)?;
                    f(&this, db, &mut state)?;
                    state.cleanup(db, &this.prefix)?;
                    this.status(&state)
                })())
            })
            .await
            .map_err(|_| unavailable())?
    }

    pub(crate) async fn settings(&self) -> Result<PublicationStatus, RpcError> {
        self.update(|_, _, _| Ok(())).await
    }

    pub(crate) async fn disable(&self) -> Result<PublicationStatus, RpcError> {
        self.update(|_, db, state| {
            if let Some(old) = state.active.take() {
                state.retired.push(old.slot);
                state.advance()?;
                state.save(db)?;
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn configure(
        &self,
        url: String,
        public_url: Option<String>,
        token: Option<SecretValue>,
    ) -> Result<PublicationStatus, RpcError> {
        self.update(move |this, db, state| {
            state.cleanup(db, &this.prefix)?;
            let replacement = token.map(|t| Secret::from(t.into_inner()));
            if let Some(secret) = &replacement {
                let text = secret.expose_str().ok_or_else(missing)?;
                if !(navak_redact::MIN_KNOWN_LEN..=credential::MAX_SECRET_LEN).contains(&text.len())
                    || !text
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
                {
                    return Err(RpcError::bad_request("invalid publication bearer token"));
                }
                this.artifacts.masking.learn(text);
            }
            // Learn the previous active value too after a restart (including when rotating);
            // it must not be accepted in a newly configured link.
            if let Some(old) = &state.active {
                let _ = this.read_credential(old)?;
            }
            let redactor = this.artifacts.masking.redactor().ok_or_else(unavailable)?;
            let url: String = base(&url, &redactor)?.into();
            let public_url = public_url
                .as_deref()
                .map(|s| base(s, &redactor).map(String::from))
                .transpose()?;
            let (slot, modified) = if let Some(secret) = replacement {
                let slot = Slot::new(&url);
                let key = slot.target(&this.prefix)?;
                state.retired.push(slot.clone());
                state.save(db)?;
                credential::write(&key, &secret).map_err(|_| unavailable())?;
                let (written, stamp) = credential::read_versioned(&key)
                    .map_err(|_| unavailable())?
                    .ok_or_else(unavailable)?;
                if written.expose() != secret.expose() {
                    return Err(unavailable());
                }
                state.retired.retain(|s| s != &slot);
                if let Some(old) = state.active.take() {
                    state.retired.push(old.slot);
                }
                (slot, stamp)
            } else {
                let old = state
                    .active
                    .as_ref()
                    .filter(|d| d.url == url)
                    .ok_or_else(missing)?;
                this.read_credential(old)?.ok_or_else(missing)?;
                if old.public_url == public_url {
                    return Ok(());
                }
                (old.slot.clone(), old.modified)
            };
            let generation = state.advance()?;
            state.active = Some(Destination {
                url,
                public_url,
                slot,
                modified,
                generation,
            });
            state.save(db)
        })
        .await
    }

    fn read_credential(&self, dest: &Destination) -> Result<Option<Secret>, RpcError> {
        if dest.slot.address_hash != format!("{:x}", Sha256::digest(dest.url.as_bytes())) {
            return Err(unavailable());
        }
        let value = credential::read_versioned(&dest.slot.target(&self.prefix)?)
            .map_err(|_| unavailable())?;
        if let Some((secret, modified)) = value {
            let text = secret.expose_str().ok_or_else(unavailable)?;
            self.artifacts.masking.learn(text);
            if modified == dest.modified {
                return Ok(Some(secret));
            }
        }
        Ok(None)
    }

    fn status(&self, state: &State) -> Result<PublicationStatus, RpcError> {
        let Some(d) = &state.active else {
            return Ok(PublicationStatus {
                url: None,
                public_url: None,
                has_token: false,
            });
        };
        let has_token = self.read_credential(d)?.is_some();
        let redactor = self.artifacts.masking.redactor().ok_or_else(unavailable)?;
        base(&d.url, &redactor)?;
        if let Some(public) = &d.public_url {
            base(public, &redactor)?;
        }
        Ok(PublicationStatus {
            url: Some(d.url.clone()),
            public_url: d.public_url.clone(),
            has_token,
        })
    }

    pub(super) async fn active(&self) -> Result<Destination, RpcError> {
        self.store
            .call(|db| Ok(State::load(db).and_then(|s| s.active.ok_or_else(missing))))
            .await
            .map_err(|_| unavailable())?
    }

    pub(super) async fn credential(&self, dest: &Destination) -> Result<Secret, RpcError> {
        let this = self.clone();
        let dest = dest.clone();
        tokio::task::spawn_blocking(move || this.read_credential(&dest)?.ok_or_else(missing))
            .await
            .map_err(|_| unavailable())?
    }
}
