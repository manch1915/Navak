//! On-demand projection from the desktop replay buffer. Never starts a session.
use super::{ReadError, SessionQueue, Source, canonical_session_id, encode, visible_session};
use navak_core::{config::Config, event::clip_with, model::AgentKind};
use navak_files::{RelPath, Root};
use navak_store::{PhoneHistorySource, Store};
use std::{io::Read, sync::Arc};

/// The specific grant and session that must still be visible at delivery.
pub(super) struct ResultGrant {
    source: Arc<Source>,
    store: Store,
    session: navak_core::model::SessionId,
    shown: PhoneHistorySource,
    device: String,
}

impl ResultGrant {
    pub(super) fn check(self) -> Result<(), ReadError> {
        if visible_session(&self.store, &self.session)? != self.shown {
            return Err(ReadError::Stale);
        }
        self.source
            .check_result_grant(&self.device, self.session.as_str())
    }
}

impl Source {
    // Read the owner's current file without running config migrations or consulting defaults
    // from the running engine. Removing the entry closes subsequent reads immediately.
    fn check_result_grant(&self, device: &str, session: &str) -> Result<(), ReadError> {
        const MAX_CONFIG: u64 = 256 * 1024;
        let paths = self.provider_paths.as_ref().ok_or(ReadError::Unavailable)?;
        let path = RelPath::parse("config.toml").map_err(|_| ReadError::Unavailable)?;
        let mut file =
            Root::pin_local_file(paths.config_dir(), &path).map_err(|_| ReadError::Forbidden)?;
        file.check_plain().map_err(|_| ReadError::Forbidden)?;
        if navak_win::file_links::link_count(file.file()).ok() != Some(1) {
            return Err(ReadError::Forbidden);
        }
        let mut text = String::new();
        let size = file
            .file()
            .take(MAX_CONFIG + 1)
            .read_to_string(&mut text)
            .map_err(|_| ReadError::Forbidden)?;
        if size as u64 > MAX_CONFIG {
            return Err(ReadError::Forbidden);
        }
        let config = Config::parse(&text)
            .map_err(|_| ReadError::Forbidden)?
            .config
            .remote;
        if config.enabled
            && config
                .tool_results
                .get(device)
                .is_some_and(|ids| ids.iter().any(|id| id == session))
        {
            Ok(())
        } else {
            Err(ReadError::Forbidden)
        }
    }

    pub(super) fn tool_result(
        self: &Arc<Self>,
        store: &Store,
        device: &str,
        query: SessionQueue,
    ) -> Result<(Vec<u8>, ResultGrant), ReadError> {
        let id = canonical_session_id(query.id)?;
        self.check_result_grant(device, id.as_str())?;
        let first = visible_session(store, &id)?;
        // Codex commandExecution carries the completed command's text independently
        // of its arguments. Other adapters may synthesize their results from inputs.
        if first.class != navak_core::model::SessionClass::Interactive
            || first.agent != AgentKind::Codex
            || !first.supports_phone_chat()
        {
            return Err(ReadError::ChatUnsupported);
        }
        self.masking.redactor().ok_or(ReadError::Unavailable)?;
        let result = self
            .tool_bus
            .as_ref()
            .ok_or(ReadError::Unavailable)?
            .latest_shell_result(&id)
            .map(|text| {
                let masked = self.masking.outbound(&text).0;
                clip_with(
                    &masked,
                    2048,
                    Some(&|text| {
                        text.match_indices(crate::redact::MASK)
                            .map(|(start, marker)| start..start + marker.len())
                            .collect()
                    }),
                )
            });
        #[cfg(test)]
        if let Some(hook) = &self.before_publish {
            hook();
        }
        let grant = ResultGrant {
            source: Arc::clone(self),
            store: store.clone(),
            session: id,
            shown: first,
            device: device.to_owned(),
        };
        Ok((encode(&serde_json::json!({ "text": result }))?, grant))
    }
}
