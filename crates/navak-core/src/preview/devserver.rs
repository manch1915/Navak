//! The browser MCP service accepts only opaque server selections and live run identities.
use serde::Deserialize;

/// Operations on the authenticated session's reviewed project server.
#[derive(Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DevserverRequest {
    /// List reviewed choices and inspect this session's current server.
    Status {},
    /// Start an approved selection in a vacant project slot.
    Start {
        /// Session-scoped opaque selection returned by status.
        selection: String,
    },
    /// Stop this exact process without affecting a replacement.
    Stop {
        /// Session-scoped selection returned by status.
        selection: String,
        /// Unique identity of the observed process.
        run_id: String,
    },
    /// Read up to twenty retained, masked lines under a separate owner decision.
    Logs {
        /// Session-scoped selection returned by status.
        selection: String,
        /// Unique identity of the observed process.
        run_id: String,
        /// Restrict the requested permission and output to error lines.
        #[serde(default)]
        errors_only: bool,
    },
}

impl DevserverRequest {
    /// Reject malformed opaque values before they enter an approval card or runtime queue.
    pub fn valid(&self) -> bool {
        let (selection, run) = match self {
            Self::Status {} => return true,
            Self::Start { selection } => (selection, None),
            Self::Stop { selection, run_id }
            | Self::Logs {
                selection, run_id, ..
            } => (selection, Some(run_id)),
        };
        selection.len() == 43
            && selection
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && run.is_none_or(|id| {
                id.len() == 36
                    && id.bytes().enumerate().all(|(i, c)| {
                        if matches!(i, 8 | 13 | 18 | 23) {
                            c == b'-'
                        } else {
                            c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
                        }
                    })
            })
    }
}

impl std::fmt::Debug for DevserverRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Status {} => "Status",
            Self::Start { .. } => "Start",
            Self::Stop { .. } => "Stop",
            Self::Logs { .. } => "Logs",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_status_and_bound_actions_pass_without_target_overrides() {
        let selection = "a".repeat(43);
        let run = "e6a33428-af83-42ec-9656-d66096cd7629";
        for args in [
            json!({"action":"status"}),
            json!({"action":"start","selection":selection}),
            json!({"action":"stop","selection":selection,"run_id":run}),
            json!({"action":"logs","selection":selection,"run_id":run,"errors_only":true}),
        ] {
            assert!(
                serde_json::from_value::<DevserverRequest>(args)
                    .unwrap()
                    .valid()
            );
        }
        for args in [
            json!({"action":"logs","selection":selection,"run_id":run,"path":"other"}),
            json!({"action":"start","selection":selection,"argv":[]}),
            json!({"action":"stop","selection":selection}),
            json!({"action":"status","port":1}),
            json!({"action":"restart"}),
            json!({"action":"start","selection":"../project"}),
        ] {
            assert!(!serde_json::from_value::<DevserverRequest>(args).is_ok_and(|r| r.valid()));
        }
    }
}
