use navak_redact::LiveRedactor;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wasmtime::{ResourceLimiter, StoreLimits, StoreLimitsBuilder};

use super::bindings::navak::plugin::{host, types};
use crate::CallError;

pub(super) struct HostState {
    pub(super) storage: Option<Arc<dyn crate::PrivateStorage>>,
    pub(super) feed: Option<Arc<dyn crate::session_feed::SessionFeed>>,
    pub(super) sender: Option<Arc<dyn crate::session_send::SessionSender>>,
    pub(super) http: Option<Arc<dyn crate::http_fetch::HttpFetcher>>,
    pub(super) http_hosts: Vec<String>,
    pub(super) outbox: Option<Arc<dyn crate::outbox_propose::OutboxProposer>>,
    pub(super) running_command: bool,
    limits: StoreLimits,
    memory: usize,
    plugin_id: String,
    log_window: Instant,
    log_lines: u8,
    redactor: Option<Arc<LiveRedactor>>,
}

impl HostState {
    pub(super) fn new(
        memory: usize,
        plugin_id: String,
        redactor: Option<Arc<LiveRedactor>>,
    ) -> Self {
        Self {
            storage: None,
            feed: None,
            sender: None,
            http: None,
            http_hosts: Vec::new(),
            outbox: None,
            running_command: false,
            limits: StoreLimitsBuilder::new()
                .memory_size(memory)
                .memories(1)
                .instances(16)
                .tables(4)
                .table_elements(4096)
                .trap_on_grow_failure(true)
                .build(),
            memory,
            plugin_id,
            redactor,
            log_window: Instant::now(),
            log_lines: 0,
        }
    }
}

impl ResourceLimiter for HostState {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory {
            return Err(wasmtime::Error::new(CallError::MemoryLimit));
        }
        self.limits.memory_growing(current, desired, maximum)
    }

    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.limits.memory_grow_failed(error)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.limits.table_growing(current, desired, maximum)
    }

    fn table_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.limits.table_grow_failed(error)
    }

    fn instances(&self) -> usize {
        self.limits.instances()
    }
    fn tables(&self) -> usize {
        self.limits.tables()
    }
    fn memories(&self) -> usize {
        self.limits.memories()
    }
}

impl types::Host for HostState {}

impl From<crate::StorageError> for host::HostError {
    fn from(error: crate::StorageError) -> Self {
        match error {
            crate::StorageError::Denied => Self::Denied,
            crate::StorageError::Limit => Self::Limit,
            crate::StorageError::Unavailable => Self::Failed("storage unavailable".into()),
        }
    }
}

impl host::Host for HostState {
    fn log(&mut self, level: host::LogLevel, message: String) {
        if self.log_window.elapsed() >= Duration::from_secs(1) {
            self.log_window = Instant::now();
            self.log_lines = 0;
        }
        if self.log_lines >= 8 {
            return;
        }
        self.log_lines += 1;
        let level = match level {
            host::LogLevel::Debug => log::Level::Debug,
            host::LogLevel::Info => log::Level::Info,
            host::LogLevel::Warn => log::Level::Warn,
            host::LogLevel::Error => log::Level::Error,
        };
        if log::log_enabled!(target: "navak_plugin", level) {
            let masked = self.redactor.as_ref().map_or_else(
                || "[plugin message omitted]".to_owned(),
                |live| live.get().redact_truncated(&message, 256).text,
            );
            let message: String = masked
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            log::log!(target: "navak_plugin", level, "[{}] {}", self.plugin_id, message);
        }
    }

    fn storage_get(&mut self, key: String) -> Result<Option<String>, host::HostError> {
        if let Some(storage) = &self.storage {
            return storage.get(key).map_err(Into::into);
        }
        Err(host::HostError::Denied)
    }

    fn storage_set(&mut self, key: String, value: String) -> Result<(), host::HostError> {
        if let Some(storage) = &self.storage {
            return storage.set(key, value).map_err(Into::into);
        }
        Err(host::HostError::Denied)
    }

    fn read_session(&mut self, session: String) -> Result<String, host::HostError> {
        use crate::session_feed::{FeedAnswer, MAX_FEED_BYTES};

        let feed = self.feed.as_ref().ok_or(host::HostError::Denied)?;
        if session.len() != 36 {
            return Err(host::HostError::Denied);
        }
        match feed.read(&session) {
            FeedAnswer::Page { json } if json.len() <= MAX_FEED_BYTES => Ok(json),
            FeedAnswer::Page { .. } | FeedAnswer::Limit => Err(host::HostError::Limit),
            FeedAnswer::Denied => Err(host::HostError::Denied),
            FeedAnswer::Unavailable => {
                Err(host::HostError::Failed("session feed unavailable".into()))
            }
        }
    }

    fn send_to_session(&mut self, session: String, text: String) -> Result<(), host::HostError> {
        use crate::session_send::{MAX_MESSAGE_BYTES, SendAnswer};
        let sender = self.sender.as_ref().ok_or(host::HostError::Denied)?;
        if text.len() > MAX_MESSAGE_BYTES {
            return Err(host::HostError::Limit);
        }
        if session.len() != 36 || text.trim().is_empty() {
            return Err(host::HostError::Denied);
        }
        match sender.send(&session, &text) {
            SendAnswer::Queued => Ok(()),
            SendAnswer::Denied => Err(host::HostError::Denied),
            SendAnswer::Limit => Err(host::HostError::Limit),
            SendAnswer::Unavailable => {
                Err(host::HostError::Failed("queue receipt unavailable".into()))
            }
        }
    }

    fn http_fetch(&mut self, url: String) -> Result<String, host::HostError> {
        use crate::http_fetch::{FetchAnswer, MAX_BODY_BYTES, MAX_URL_BYTES, permitted_url};
        let http = self.http.as_ref().ok_or(host::HostError::Denied)?;
        if url.len() > MAX_URL_BYTES {
            return Err(host::HostError::Limit);
        }
        let url = permitted_url(&url, &self.http_hosts).ok_or(host::HostError::Denied)?;
        match http.fetch(url.as_str()) {
            FetchAnswer::Body { text } if text.len() <= MAX_BODY_BYTES => Ok(text),
            FetchAnswer::Body { .. } | FetchAnswer::Limit => Err(host::HostError::Limit),
            FetchAnswer::Denied => Err(host::HostError::Denied),
            FetchAnswer::Unavailable => {
                Err(host::HostError::Failed("HTTPS response unavailable".into()))
            }
        }
    }

    fn outbox_propose(
        &mut self,
        kind: String,
        summary: String,
        payload_json: String,
    ) -> Result<String, host::HostError> {
        use crate::outbox_propose::{InputError, Proposal, ProposalAnswer};
        let outbox = self
            .outbox
            .as_ref()
            .filter(|_| self.running_command)
            .ok_or(host::HostError::Denied)?;
        let request = Proposal {
            kind,
            summary,
            payload_json,
        };
        request.validate().map_err(|error| match error {
            InputError::Denied => host::HostError::Denied,
            InputError::Limit => host::HostError::Limit,
        })?;
        match outbox.propose(&request) {
            ProposalAnswer::Held { id } if canonical_card_id(&id) => Ok(id),
            ProposalAnswer::Denied => Err(host::HostError::Denied),
            ProposalAnswer::Limit => Err(host::HostError::Limit),
            ProposalAnswer::Held { .. } | ProposalAnswer::Unavailable => {
                Err(host::HostError::Failed("outbox receipt unavailable".into()))
            }
        }
    }
}

fn canonical_card_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}
