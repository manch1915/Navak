use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom as _, SystemRandom},
};
use std::{
    cmp::Reverse,
    collections::HashMap,
    time::{Duration, Instant},
};

mod rejection;
use rejection::CardAction;

const BATCH: u32 = 64;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Permission,
    Outbox,
}

type Key = (i64, Kind, u64);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    before: Option<String>,
    limit: Option<u32>,
}

#[derive(PartialEq, Serialize)]
struct Item {
    kind: Kind,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<CardAction>,
    at: i64,
    #[serde(skip)]
    session: SessionId,
    #[serde(skip)]
    sequence: u64,
}

impl Item {
    fn key(&self) -> Key {
        (self.at, self.kind, self.sequence)
    }
}

#[derive(Serialize)]
struct Page {
    items: Vec<Item>,
    next_cursor: Option<String>,
}

// Only the last published row anchors a continuation. Seal the order key so
// interleaved private sequence numbers cannot be inferred across pages.
const CONTEXT: &[u8] = b"skiff/phone.pending/v1";

fn cursor_key(source: &Source) -> Result<LessSafeKey, ReadError> {
    UnboundKey::new(&AES_128_GCM, &source.cursor_key)
        .map(LessSafeKey::new)
        .map_err(|_| ReadError::Unavailable)
}

fn seal(source: &Source, (at, kind, seq): Key) -> Result<String, ReadError> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| ReadError::Unavailable)?;
    let mut data = at.to_be_bytes().to_vec();
    data.push(u8::from(kind == Kind::Outbox));
    data.extend(seq.to_be_bytes());
    cursor_key(source)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(CONTEXT),
            &mut data,
        )
        .map_err(|_| ReadError::Unavailable)?;
    Ok(URL_SAFE_NO_PAD.encode([nonce.as_slice(), &data].concat()))
}

fn unseal(source: &Source, cursor: &str) -> Result<Key, ReadError> {
    let mut bytes = [0; 45];
    if cursor.len() != 60 || URL_SAFE_NO_PAD.decode_slice(cursor, &mut bytes).is_err() {
        return Err(ReadError::Invalid);
    }
    let (nonce, data) = bytes.split_at_mut(12);
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| ReadError::Invalid)?;
    let data = cursor_key(source)?
        .open_in_place(nonce, Aad::from(CONTEXT), data)
        .map_err(|_| ReadError::Stale)?;
    let at = i64::from_be_bytes(data[..8].try_into().map_err(|_| ReadError::Invalid)?);
    let kind = match data[8] {
        0 => Kind::Permission,
        1 => Kind::Outbox,
        _ => return Err(ReadError::Invalid),
    };
    let seq = u64::from_be_bytes(data[9..].try_into().map_err(|_| ReadError::Invalid)?);
    Ok((at, kind, seq))
}

impl Devices {
    pub(super) fn pending_page(
        &self,
        source: &Source,
        query: Query,
        caller: &navak_remote::RemoteCaller,
        credential: navak_remote::TokenHash,
    ) -> Result<Vec<u8>, ReadError> {
        let limit = page_size(query.limit, 30)? as usize;
        let before = query
            .before
            .as_deref()
            .map(|s| unseal(source, s))
            .transpose()?;
        source.masking.redactor().ok_or(ReadError::Unavailable)?;
        let reader = Reader {
            source,
            store: &self.store,
            folders: navak_sessions::folders::FolderCache::system(),
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let snapshot = || {
            let manager = self.sender.as_ref().ok_or(ReadError::Unavailable)?;
            reader.snapshot(manager.phone_permissions(), before, limit)
        };
        let mut items = snapshot()?;
        #[cfg(test)]
        if let Some(hook) = &source.before_publish {
            hook();
        }
        if snapshot()? != items {
            return Err(ReadError::Stale);
        }
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            Some(seal(source, items[limit - 1].key())?)
        } else {
            None
        };
        for item in &mut items {
            self.attach_rejection(source, item, caller, credential)?;
        }
        encode(&Page { items, next_cursor })
    }
}

struct Reader<'a> {
    source: &'a Source,
    store: &'a Store,
    folders: navak_sessions::folders::FolderCache,
    deadline: Instant,
}

impl Reader<'_> {
    fn snapshot(
        &self,
        permissions: Vec<(u64, SessionId, i64)>,
        before: Option<Key>,
        limit: usize,
    ) -> Result<Vec<Item>, ReadError> {
        let mut permissions: Vec<_> = permissions
            .into_iter()
            .map(|(seq, id, at)| ((at, Kind::Permission, seq), id))
            .filter(|(key, _)| before.is_none_or(|b| *key < b))
            .collect();
        permissions.sort_unstable_by_key(|(key, _)| Reverse(*key));
        let mut permissions = permissions.into_iter().peekable();
        let since = jiff::Timestamp::now()
            .as_millisecond()
            .saturating_sub(navak_core::outbox::OUTBOX_PENDING_TTL_MS);
        // At equal times outbox sorts before permission in descending order.
        let mut boundary = match before {
            Some((at, Kind::Permission, _)) => (at, 0),
            Some((at, Kind::Outbox, seq)) => {
                (at, i64::try_from(seq).map_err(|_| ReadError::Invalid)?)
            }
            None => (i64::MAX, i64::MAX),
        };
        let mut titles = HashMap::new();
        let mut items = Vec::with_capacity(limit + 1);
        loop {
            if Instant::now() >= self.deadline {
                return Err(ReadError::Unavailable);
            }
            let batch = self
                .store
                .call_blocking(move |db| db.phone_pending_outbox(since, boundary, BATCH))?;
            let exhausted = batch.len() < BATCH as usize;
            if let Some((seq, _, at)) = batch.last() {
                boundary = (
                    *at,
                    i64::try_from(*seq).map_err(|_| ReadError::Unavailable)?,
                );
            }
            let mut outbox = batch
                .into_iter()
                .map(|(seq, id, at)| ((at, Kind::Outbox, seq), id))
                .peekable();
            loop {
                let row = match (permissions.peek(), outbox.peek()) {
                    (Some(p), Some(o)) if p.0 > o.0 => permissions.next(),
                    (_, Some(_)) => outbox.next(),
                    (_, None) if exhausted => permissions.next(),
                    _ => None,
                };
                let Some(((at, kind, sequence), session)) = row else {
                    break;
                };
                if Instant::now() >= self.deadline {
                    return Err(ReadError::Unavailable);
                }
                if titles.len() == BATCH as usize {
                    titles.clear();
                }
                let title = match titles.entry(session.clone()) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let id = session.clone();
                        let title = self
                            .store
                            .call_blocking(move |db| db.phone_pending_session(&id))?
                            .filter(|(path, _)| {
                                self.folders.visible_plain_project_name(
                                    path.strip_prefix(r"\\?\").unwrap_or(path),
                                ) && visible_folder(&self.folders, path)
                            })
                            .map(|(_, title)| masked(&self.source.masking, &title, 256));
                        e.insert(title)
                    }
                };
                if let Some(title) = title {
                    items.push(Item {
                        kind,
                        at,
                        title: title.clone(),
                        session,
                        sequence,
                        action: None,
                    });
                    if items.len() > limit {
                        return Ok(items);
                    }
                }
            }
            if exhausted {
                return Ok(items);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::{
        model::{AgentKind, NewSession, SessionClass},
        outbox::{NewOutboxEntry, TextSource},
    };

    #[test]
    fn pending_keyset_crosses_private_rows_and_equal_timestamps() {
        let project = tempfile::Builder::new()
            .prefix("phone-pending-")
            .tempdir()
            .unwrap();
        let hidden = project.path().join("scratch-workspaces");
        std::fs::create_dir(&hidden).unwrap();
        let mut db = navak_store::Db::open_in_memory().unwrap();
        let session = |cwd: &std::path::Path| NewSession {
            agent: AgentKind::Codex,
            cwd: cwd.display().to_string(),
            title: None,
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
            provider: None,
        };
        let visible = db.create_session(&session(project.path())).unwrap().id;
        let private = db.create_session(&session(&hidden)).unwrap().id;
        db.set_custom_title(&visible, Some("Notes")).unwrap();
        db.set_custom_title(&private, Some("Private fixture"))
            .unwrap();

        let at = jiff::Timestamp::now().as_millisecond();
        for i in 0..1027 {
            // 513 visible entries behind 514 newer entries in one hidden project.
            db.enqueue_outbox(&NewOutboxEntry {
                idempotency_key: format!("fixture-{i}"),
                session_id: if i < 513 { &visible } else { &private }.clone(),
                class: "message".into(),
                recipient: "fixture".into(),
                text: "fixture".into(),
                source: TextSource::Agent,
                translation: None,
                cwd: None,
                created_at: at,
            })
            .unwrap();
        }
        let store = Store::spawn(db).unwrap();
        let source = Source::new(Masking::detached(), None, None);
        let reader = Reader {
            source: &source,
            store: &store,
            folders: navak_sessions::folders::FolderCache::with_temp_roots([]),
            deadline: Instant::now() + Duration::from_secs(60),
        };
        let permissions = vec![(1, visible.clone(), at), (2, private, at + 1)];
        let mut before = None;
        let mut keys = Vec::new();
        loop {
            let limit = if before.is_none() { 1 } else { 30 };
            let page = reader.snapshot(permissions.clone(), before, limit).unwrap();
            for row in page.iter().take(limit) {
                assert!(row.session == visible && row.title == "Notes");
                keys.push(row.key());
            }
            if page.len() <= limit {
                break;
            }
            let cursor = seal(&source, *keys.last().unwrap()).unwrap();
            before = Some(unseal(&source, &cursor).unwrap());
        }
        assert_eq!(keys.len(), 514);
        assert!(keys.windows(2).all(|pair| pair[0] > pair[1]));
        assert!(keys.last() == Some(&(at, Kind::Permission, 1)));
    }
}
