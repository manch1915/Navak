//! Bounded projections for a paired read-only phone. No desktop dispatch is involved.
use navak_core::model::{SessionId, SessionState};
use navak_remote::{AuthError, Forbidden, Scope};
use navak_store::{PhoneHistorySource, Store};
use serde::{Deserialize, Serialize};
use std::{
    net::TcpStream,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use super::Devices;
use crate::secrets::Masking;

mod history;
mod live;
mod pending;
mod tool_result;

pub(crate) use navak_ipc::PhoneRead as Operation;

pub(crate) const MAX_REQUEST_BYTES: usize = 4096;

#[derive(Debug)]
pub(crate) enum ReadError {
    Unauthorized,
    Forbidden,
    RateLimited(u64),
    AtCapacity,
    Invalid,
    Missing,
    ChatUnsupported,
    DesktopReview,
    Stale,
    Unavailable,
}

impl From<AuthError> for ReadError {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Locked { until } => Self::RateLimited(until),
            AuthError::Store(_) => Self::Unavailable,
            _ => Self::Unauthorized,
        }
    }
}

impl From<navak_store::Error> for ReadError {
    fn from(error: navak_store::Error) -> Self {
        if matches!(error, navak_store::Error::SessionNotFound(_)) {
            Self::Missing
        } else {
            Self::Unavailable
        }
    }
}

pub(crate) struct Source {
    masking: Masking,
    claude: Option<PathBuf>,
    codex: Option<PathBuf>,
    provider_paths: Option<navak_core::paths::Paths>,
    tool_bus: Option<navak_ipc::EventBus>,
    cursor_key: [u8; 16],
    list_observers: live::Observers,
    #[cfg(test)]
    pub(crate) before_publish: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Keeps the checked project, Git marker and history file pinned while the child buffers a page.
pub(crate) struct PluginFeedOrigin {
    project: PluginProject,
    page: history::Page,
}

/// Pins the visible project and its Git marker while a plugin invocation is in flight.
pub(crate) struct PluginProject((navak_files::HeldRoot, Option<navak_files::HeldRoot>));

impl PluginProject {
    pub(crate) fn pin(path: &str) -> Option<Self> {
        hold_visible_folder(&navak_sessions::folders::FolderCache::system(), path).map(Self)
    }

    pub(crate) fn while_current<T>(&self, path: &str, publish: impl FnOnce() -> T) -> Option<T> {
        let current = hold_visible_folder(&navak_sessions::folders::FolderCache::system(), path)?;
        let ids = |pins: &(navak_files::HeldRoot, Option<navak_files::HeldRoot>)| {
            Some((
                pins.0.identity().ok()?,
                pins.1
                    .as_ref()
                    .map(navak_files::HeldRoot::identity)
                    .transpose()
                    .ok()?,
            ))
        };
        if ids(&current)? != ids(&self.0)? {
            return None;
        }
        Some(publish())
    }
}

impl PluginFeedOrigin {
    pub(crate) fn while_current<T>(
        &mut self,
        path: &str,
        publish: impl FnOnce() -> T,
    ) -> Option<T> {
        self.project
            .while_current(path, || self.page.current_file().then(publish))
            .flatten()
    }
}

/// Data prepared for one owner-selected plugin read.
pub(crate) struct PluginFeedPage {
    pub(crate) owner: PhoneHistorySource,
    pub(crate) generation: u64,
    pub(crate) json: String,
    pub(crate) origin: PluginFeedOrigin,
}

impl Source {
    pub(crate) fn new(masking: Masking, claude: Option<PathBuf>, codex: Option<PathBuf>) -> Self {
        Self {
            masking,
            claude,
            codex,
            provider_paths: None,
            tool_bus: None,
            cursor_key: *uuid::Uuid::new_v4().as_bytes(),
            list_observers: live::Observers::new(),
            #[cfg(test)]
            before_publish: None,
        }
    }

    pub(crate) fn with_tool_bus(mut self, bus: navak_ipc::EventBus) -> Self {
        self.tool_bus = Some(bus);
        self
    }

    pub(crate) fn with_provider_paths(mut self, paths: navak_core::paths::Paths) -> Self {
        self.provider_paths = Some(paths);
        self
    }
}

/// HTTP/1.1 keep-alive is disabled. Keep the registration until hyper has
/// finished writing this connection, including buffered response bytes.
pub(crate) struct ReadConnection {
    socket: TcpStream,
    registration: OnceLock<navak_remote::SocketRegistration>,
}

/// A projection prepared on a blocking thread and handed back to the HTTP task.
pub(crate) struct ReadPage {
    bytes: Vec<u8>,
    tool_grant: Option<tool_result::ResultGrant>,
    known: navak_redact::SharedKnown,
    generation: u64,
}

impl ReadPage {
    /// A mask change while reading, checking the grant or waiting to resume on
    /// the HTTP task invalidates the whole page, including its cursor.
    pub(crate) async fn release(
        mut self,
        slot: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<Vec<u8>, ReadError> {
        if let Some(grant) = self.tool_grant.take() {
            tokio::task::spawn_blocking(move || {
                let _slot = slot;
                grant.check()
            })
            .await
            .map_err(|_| ReadError::Unavailable)??;
        }
        if self.known.generation() != self.generation {
            return Err(ReadError::Stale);
        }
        Ok(self.bytes)
    }
}

impl ReadConnection {
    pub(crate) fn new(socket: TcpStream) -> Self {
        Self {
            socket,
            registration: OnceLock::new(),
        }
    }
}

impl Devices {
    pub(crate) fn with_phone_reads(mut self, source: impl Into<Arc<Source>>) -> Self {
        self.reads = Some(source.into());
        self
    }

    pub(crate) fn register_response(
        &self,
        token: &str,
        caller: &navak_remote::RemoteCaller,
        required: Option<Scope>,
        connection: &ReadConnection,
    ) -> Result<(), ReadError> {
        let registration = self
            .connections
            .register(&caller.device, &connection.socket, || {
                self.authenticate_device(token).is_ok_and(|current| {
                    current
                        .client_kind()
                        .permits_device_response(caller.device.as_str(), required)
                })
            })
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::WouldBlock {
                    ReadError::AtCapacity
                } else {
                    ReadError::Unavailable
                }
            })?
            .ok_or(ReadError::Unauthorized)?;
        connection
            .registration
            .set(registration)
            .map_err(|_| ReadError::Unavailable)
    }

    fn begin_read(
        &self,
        op: Operation,
        token: &str,
        connection: &ReadConnection,
    ) -> Result<(navak_remote::RemoteCaller, &Arc<Source>), ReadError> {
        self.begin_projection(token, connection, op.scope(), |caller| match op {
            Operation::ToolResult => self.gate.authorize_phone_tool_result(caller),
            Operation::Pending => self.gate.authorize_phone_pending(caller),
            _ => self.gate.authorize(caller, op.method(), None),
        })
    }

    fn begin_projection(
        &self,
        token: &str,
        connection: &ReadConnection,
        scope: Scope,
        authorize: impl FnOnce(&navak_remote::RemoteCaller) -> Result<(), Forbidden>,
    ) -> Result<(navak_remote::RemoteCaller, &Arc<Source>), ReadError> {
        let caller = self.authenticate_device(token)?;
        authorize(&caller).map_err(|err| match err {
            Forbidden::RateLimited { retry_at } => ReadError::RateLimited(retry_at),
            Forbidden::NoLongerAuthorized => ReadError::Unauthorized,
            _ => ReadError::Forbidden,
        })?;
        let source = self.reads.as_ref().ok_or(ReadError::Unavailable)?;
        self.register_response(token, &caller, Some(scope), connection)?;
        Ok((caller, source))
    }

    pub(crate) fn list_changes(
        self,
        token: String,
        body: &[u8],
        connection: &ReadConnection,
    ) -> Result<ListChanges, ReadError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Since {
            cursor: String,
        }

        let (caller, source) = self.begin_read(Operation::List, &token, connection)?;
        let Since { cursor } = params(body)?;
        let query = List::from_cursor(&cursor)?;
        let pages = source
            .list_observers
            .subscribe(source, &self.store, query)?;
        Ok(ListChanges {
            pages,
            cursor,
            devices: self,
            token,
            device: caller.device,
        })
    }

    pub(crate) fn phone_read(
        &self,
        op: Operation,
        token: &str,
        body: &[u8],
        connection: &ReadConnection,
    ) -> Result<ReadPage, ReadError> {
        let (caller, source) = self.begin_read(op, token, connection)?;
        let known = source.masking.known();
        let generation = known.generation();
        let mut tool_grant = None;
        let bytes = match op {
            Operation::List => encode(&source.sessions(
                &self.store,
                params(body)?,
                &navak_sessions::folders::FolderCache::system(),
            )?)?,
            Operation::Transcript => encode(&source.transcript(&self.store, params(body)?)?)?,
            Operation::Queue => source.queue(&self.store, params(body)?)?,
            Operation::ToolResult => {
                let (bytes, grant) =
                    source.tool_result(&self.store, caller.device.as_str(), params(body)?)?;
                tool_grant = Some(grant);
                bytes
            }
            Operation::Pending => self.pending_page(
                source,
                params(body)?,
                &caller,
                navak_remote::TokenHash::of(token),
            )?,
        };
        self.check_scope(token, &caller.device, op.scope())?;
        Ok(ReadPage {
            bytes,
            tool_grant,
            known: known.clone(),
            generation,
        })
    }

    pub(super) fn check_read(
        &self,
        token: &str,
        device: &navak_remote::DeviceId,
    ) -> Result<(), ReadError> {
        self.check_scope(token, device, Scope::Read)
    }

    fn check_scope(
        &self,
        token: &str,
        device: &navak_remote::DeviceId,
        scope: Scope,
    ) -> Result<(), ReadError> {
        let current = self.authenticate_device(token)?;
        if !current
            .client_kind()
            .permits_device_response(device.as_str(), Some(scope))
        {
            return Err(ReadError::Forbidden);
        }
        Ok(())
    }
}

pub(crate) struct ListChanges {
    pages: live::Subscription,
    cursor: String,
    devices: Devices,
    token: String,
    device: navak_remote::DeviceId,
}

impl ListChanges {
    pub(crate) async fn changed(mut self) -> bool {
        if !self.pages.differs_from(&self.cursor).await {
            return false;
        }
        tokio::task::spawn_blocking(move || {
            self.devices.check_read(&self.token, &self.device).is_ok()
        })
        .await
        .unwrap_or(false)
    }
}

pub(super) fn params<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, ReadError> {
    navak_ipc::framing::decode_object(bytes, MAX_REQUEST_BYTES).map_err(|_| ReadError::Invalid)
}

fn encode(data: &impl Serialize) -> Result<Vec<u8>, ReadError> {
    let bytes = serde_json::to_vec(data).map_err(|_| ReadError::Unavailable)?;
    if bytes.len() > 400 * 1024 {
        return Err(ReadError::Unavailable);
    }
    Ok(bytes)
}

fn page_size(requested: Option<u32>, max: u32) -> Result<u32, ReadError> {
    let n = requested.unwrap_or(20);
    if (1..=max).contains(&n) {
        Ok(n)
    } else {
        Err(ReadError::Invalid)
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
struct List {
    #[serde(default)]
    offset: u32,
    limit: Option<u32>,
}

impl List {
    // The query is already public to the client. Binding it to the cursor lets
    // each listener re-read precisely the original page without a server cache.
    fn from_cursor(cursor: &str) -> Result<Self, ReadError> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        if cursor.len() != 22 {
            return Err(ReadError::Invalid);
        }
        let bytes: [u8; 16] = URL_SAFE_NO_PAD
            .decode(cursor)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or(ReadError::Invalid)?;
        let offset = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let limit = page_size(Some(u32::from(bytes[4])), 50)?;
        if offset > 100_000 {
            return Err(ReadError::Invalid);
        }
        Ok(Self {
            offset,
            limit: Some(limit),
        })
    }
}

#[derive(PartialEq, Serialize)]
struct SessionRow {
    id: SessionId,
    title: String,
    state: SessionState,
    last_activity_at: i64,
}
#[derive(PartialEq, Serialize)]
struct SessionPage {
    sessions: Vec<SessionRow>,
    next_offset: Option<u32>,
    list_cursor: String,
}

impl Source {
    // Only fields in this masked page, its order and pagination affect the cursor.
    fn list_cursor(
        &self,
        offset: u32,
        limit: u32,
        rows: &[SessionRow],
        next_offset: Option<u32>,
    ) -> Result<String, ReadError> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use hmac::{Hmac, Mac};
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&self.cursor_key)
            .map_err(|_| ReadError::Unavailable)?;
        let mut bytes = [0; 16];
        bytes[..4].copy_from_slice(&offset.to_be_bytes());
        bytes[4] = limit as u8;
        mac.update(b"phone-list-page\0");
        mac.update(&bytes[..5]);
        mac.update(&serde_json::to_vec(&(rows, next_offset)).map_err(|_| ReadError::Unavailable)?);
        bytes[5..].copy_from_slice(&mac.finalize().into_bytes()[..11]);
        Ok(URL_SAFE_NO_PAD.encode(bytes))
    }

    fn sessions(
        &self,
        store: &Store,
        query: List,
        folders: &navak_sessions::folders::FolderCache,
    ) -> Result<SessionPage, ReadError> {
        const MAX_OFFSET: u32 = 100_000;
        const MAX_ROWS: usize = 4096;
        const MAX_PROJECTS: usize = 256;
        const BATCH: usize = 64;
        let limit = page_size(query.limit, 50)?;
        if query.offset > MAX_OFFSET {
            return Err(ReadError::Invalid);
        }
        let revision = store.call_blocking(|db| db.list_revision())?;
        let mut after = None;
        let mut scanned = 0;
        let mut skipped = 0;
        let mut projects = std::collections::HashMap::new();
        let mut selected = Vec::with_capacity(limit as usize + 1);
        'scan: loop {
            // At the row budget only one extra candidate is needed to tell
            // exhaustion from the exact end of the catalog.
            let batch = BATCH.min(MAX_ROWS + 1 - scanned);
            let page =
                store.call_blocking(move |db| db.phone_candidates(after.as_ref(), batch as u32))?;
            let done = page.len() < batch;
            // Fetch ahead in small batches. Stop checking folders immediately
            // when the next visible result proves continuation.
            after = page.last().map(|(id, activity, _)| (*activity, id.clone()));
            for (id, _, path) in page {
                if scanned == MAX_ROWS {
                    return Err(ReadError::Unavailable);
                }
                scanned += 1;
                if !folders.visible_plain_project_name(path.strip_prefix(r"\\?\").unwrap_or(&path))
                {
                    continue;
                }
                let visible = if let Some(known) = projects.get(&path) {
                    *known
                } else {
                    if projects.len() == MAX_PROJECTS {
                        return Err(ReadError::Unavailable);
                    }
                    let visible = visible_folder(folders, &path);
                    projects.insert(path.clone(), visible);
                    visible
                };
                if !visible {
                    continue;
                }
                if skipped < query.offset {
                    skipped += 1;
                } else {
                    selected.push((id, path));
                    if selected.len() > limit as usize {
                        break 'scan;
                    }
                }
            }
            if done {
                break;
            }
        }
        #[cfg(test)]
        if let Some(hook) = &self.before_publish {
            hook();
        }
        // Recheck only the distinct paths visited on this request. A store
        // revision catches inserts and changes while keyset pages were read.
        if projects
            .iter()
            .any(|(path, visible)| visible_folder(folders, path) != *visible)
        {
            return Err(ReadError::Stale);
        }
        let ids = selected
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        let (latest, rows) =
            store.call_blocking(move |db| Ok((db.list_revision()?, db.phone_sessions(&ids)?)))?;
        if latest != revision
            || rows.len() != selected.len()
            || rows
                .iter()
                .zip(&selected)
                .any(|((id, _, _, _, path), expected)| id != &expected.0 || path != &expected.1)
        {
            return Err(ReadError::Stale);
        }
        let next = query.offset + limit;
        let next_offset = (rows.len() > limit as usize && next <= MAX_OFFSET).then_some(next);
        self.masking.redactor().ok_or(ReadError::Unavailable)?;
        let sessions: Vec<_> = rows
            .into_iter()
            .take(limit as usize)
            .map(|(id, title, state, last_activity_at, _)| SessionRow {
                id,
                state,
                last_activity_at,
                title: masked(&self.masking, &title, 256),
            })
            .collect();
        let list_cursor = self.list_cursor(query.offset, limit, &sessions, next_offset)?;
        Ok(SessionPage {
            sessions,
            next_offset,
            list_cursor,
        })
    }

    fn queue(&self, store: &Store, query: SessionQueue) -> Result<Vec<u8>, ReadError> {
        let id = canonical_session_id(query.id)?;
        let visible = visible_session(store, &id)?;
        let queue_id = id.clone();
        let (rows, more) = store.call_blocking(move |db| db.open_queue_previews(&queue_id))?;
        self.masking.redactor().ok_or(ReadError::Unavailable)?;
        let items = rows
            .iter()
            .map(|row| QueueEntry {
                text: row.text.as_deref().map(|s| masked(&self.masking, s, 512)),
                status: row.status,
                delivery: row.delivery,
            })
            .collect();
        #[cfg(test)]
        if let Some(hook) = &self.before_publish {
            hook();
        }
        if visible_session(store, &id)? != visible {
            return Err(ReadError::Stale);
        }
        // An edit or removal during masking must not publish the former text.
        if !store.call_blocking(move |db| Ok(db.open_queue_previews(&id)? == (rows, more)))? {
            return Err(ReadError::Stale);
        }
        encode(&QueuePage { items, more })
    }

    /// A plugin receives only the bounded, masked top-level messages of its chosen session.
    pub(crate) fn plugin_feed(
        &self,
        store: &Store,
        id: &SessionId,
    ) -> Result<PluginFeedPage, navak_plugins::session_feed::FeedAnswer> {
        use navak_plugins::session_feed::{FeedAnswer, MAX_FEED_BYTES};
        let generation = self.masking.known().generation();
        let first = visible_session(store, id).map_err(|_| FeedAnswer::Denied)?;
        let project = PluginProject::pin(&first.project).ok_or(FeedAnswer::Denied)?;
        let page = history::page(self, &first, None, 8).map_err(|_| FeedAnswer::Unavailable)?;
        let json = page.plugin_json().map_err(|_| FeedAnswer::Unavailable)?;
        if json.len() > MAX_FEED_BYTES {
            return Err(FeedAnswer::Limit);
        }
        if self.masking.outbound(&json).1 != 0 {
            return Err(FeedAnswer::Denied);
        }
        if self.masking.known().generation() != generation
            || visible_session(store, id).ok().as_ref() != Some(&first)
        {
            return Err(FeedAnswer::Denied);
        }
        Ok(PluginFeedPage {
            owner: first,
            generation,
            json,
            origin: PluginFeedOrigin { project, page },
        })
    }

    fn transcript(&self, store: &Store, query: Transcript) -> Result<history::Page, ReadError> {
        let limit = page_size(query.limit, 30)? as usize;
        if query.before.as_ref().is_some_and(|c| c.len() > 100) {
            return Err(ReadError::Invalid);
        }
        let id = canonical_session_id(query.id)?;
        let first = visible_session(store, &id)?;
        let page = history::page(self, &first, query.before.as_deref(), limit)?;
        #[cfg(test)]
        if let Some(hook) = &self.before_publish {
            hook();
        }
        if visible_session(store, &id)? != first {
            return Err(ReadError::Stale);
        }
        Ok(page)
    }
}

fn local_volume(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    path.is_absolute() && navak_win::file_links::is_local_ntfs(letter).unwrap_or(false)
}

fn visible_folder(folders: &navak_sessions::folders::FolderCache, name: &str) -> bool {
    hold_visible_folder(folders, name).is_some()
}

/// Hold every checked component and an existing repository marker against replacement.
/// Absence of a nearer .git marker is observed during this scan.
pub(super) fn hold_visible_folder(
    folders: &navak_sessions::folders::FolderCache,
    name: &str,
) -> Option<(navak_files::HeldRoot, Option<navak_files::HeldRoot>)> {
    let path = std::path::Path::new(name);
    if !local_volume(path) || path.components().count() > 128 {
        return None;
    }
    let held = navak_files::Root::pin_local_dir(path).ok()?;
    let plain = held.launch_path().ok()?;
    if !plain
        .to_str()
        .is_some_and(|p| folders.visible_plain_project_name(p))
    {
        return None;
    }
    // The ordinary desktop classifier reads the closest .git marker. A file
    // can point anywhere: omit that worktree without opening the pointer.
    // A regular .git directory, or no marker, needs no external lookup.
    for dir in plain.ancestors() {
        match navak_files::Root::pin_local_dir(&dir.join(".git")) {
            Ok(marker) => return Some((held, Some(marker))),
            Err(navak_files::Error::NotFound) => {}
            Err(_) => return None,
        }
    }
    Some((held, None))
}

pub(super) fn canonical_session_id(id: String) -> Result<SessionId, ReadError> {
    let parsed = uuid::Uuid::parse_str(&id).map_err(|_| ReadError::Invalid)?;
    if parsed.to_string() != id {
        return Err(ReadError::Invalid);
    }
    Ok(SessionId(id))
}

pub(crate) fn visible_session(
    store: &Store,
    id: &SessionId,
) -> Result<PhoneHistorySource, ReadError> {
    let id = id.clone();
    let session = store.call_blocking(move |db| db.phone_history_source(&id))?;
    if !visible_folder(
        &navak_sessions::folders::FolderCache::system(),
        &session.project,
    ) {
        return Err(ReadError::Missing);
    }
    Ok(session)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionQueue {
    id: String,
}

#[derive(Serialize)]
struct QueueEntry {
    text: Option<String>,
    status: navak_core::model::QueueStatus,
    delivery: navak_core::model::DeliveryMode,
}

#[derive(Serialize)]
struct QueuePage {
    items: Vec<QueueEntry>,
    more: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transcript {
    id: String,
    before: Option<String>,
    limit: Option<u32>,
}

// The full field enters the current rules and known-value matcher before the
// output is shortened. A field outside the input budget is omitted whole.
fn masked(masking: &Masking, text: &str, max: usize) -> String {
    if text.len() > 512 * 1024 {
        return String::new();
    }
    let (full, _) = masking.outbound(text);
    // The title imported from a message can already have folded line breaks.
    // Keep only the original words before the first transport attachment note.
    let prefix = ["Attached files:", "(Attachments no longer available:"]
        .iter()
        .filter_map(|marker| text.find(marker))
        .min();
    if let Some(i) = prefix {
        let safe = masking.outbound(text[..i].trim_end()).0;
        // A known secret can straddle the boundary between words and marker.
        if !full.starts_with(&safe) {
            return String::new();
        }
        return navak_core::event::clip_with(&safe, max, None);
    }
    navak_core::event::clip_with(&full, max, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recent_phone_page_succeeds_with_more_projects_than_fits_in_one_request() {
        use navak_core::model::{AgentKind, NewSession, SessionClass};
        let root = tempfile::Builder::new()
            .prefix("phone-projects-")
            .tempdir()
            .unwrap();
        let mut db = navak_store::Db::open_in_memory().unwrap();
        let mut visible = Vec::new();
        for at in 0..257 {
            let path = root.path().join(at.to_string());
            std::fs::create_dir(&path).unwrap();
            let row = db
                .create_session(&NewSession {
                    agent: AgentKind::Claude,
                    cwd: path.to_string_lossy().into_owned(),
                    title: None,
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                    provider: None,
                })
                .unwrap();
            db.touch_session(&row.id, at).unwrap();
            visible.push(row.id);
        }
        visible.reverse();
        let store = Store::spawn(db).unwrap();
        let folders = navak_sessions::folders::FolderCache::with_temp_roots(Vec::new());
        let source = Source::new(Masking::detached(), None, None);
        let page = source
            .sessions(
                &store,
                List {
                    offset: 0,
                    limit: Some(20),
                },
                &folders,
            )
            .unwrap();
        assert_eq!(page.next_offset, Some(20));
        assert!(
            page.sessions
                .into_iter()
                .map(|row| row.id)
                .eq(visible[..20].iter().cloned())
        );
        // A request this far down really has to visit the 257th distinct
        // directory. It fails as a whole even if earlier rows were collected.
        assert!(matches!(
            source.sessions(
                &store,
                List {
                    offset: 254,
                    limit: Some(2)
                },
                &folders
            ),
            Err(ReadError::Unavailable)
        ));
    }

    #[test]
    fn project_visibility_does_not_follow_a_git_file_or_linked_project() {
        let root = tempfile::Builder::new()
            .prefix("phone-project-")
            .tempdir()
            .unwrap();
        let here = root.path().join("ordinary");
        std::fs::create_dir(&here).unwrap();
        let folders = navak_sessions::folders::FolderCache::with_temp_roots(Vec::new());
        assert!(visible_folder(&folders, here.to_str().unwrap()));
        std::fs::write(here.join(".git"), "gitdir: ../other/.git/worktrees/a").unwrap();
        assert!(!visible_folder(&folders, here.to_str().unwrap()));
        let link = root.path().join("linked-project");
        navak_win::junction::create(&link, &here).unwrap();
        assert!(!visible_folder(&folders, link.to_str().unwrap()));
        navak_win::junction::remove(&link).unwrap();
    }
}
