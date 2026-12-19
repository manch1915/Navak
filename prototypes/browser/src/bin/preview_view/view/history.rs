use serde::Deserialize;
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;

use super::*;
use crate::{cdp_allowlist::Caller, cdp_method};

#[derive(Deserialize)]
struct History {
    #[serde(rename = "currentIndex")]
    current: usize,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: i32,
}

/// Only the three opaque entry IDs survive the browser callback.
pub(super) struct Cursor {
    pub previous: Option<i32>,
    pub current: i32,
    pub next: Option<i32>,
}

impl Cursor {
    fn parse(json: &str) -> Option<Self> {
        if json.len() > 1024 * 1024 {
            return None;
        }
        let history: History = serde_json::from_str(json).ok()?;
        if history.entries.len() > 256 {
            return None;
        }
        let current = history.entries.get(history.current)?.id;
        let previous = history
            .current
            .checked_sub(1)
            .map(|i| history.entries[i].id);
        let next = history.entries.get(history.current + 1).map(|e| e.id);
        Some(Self {
            previous,
            current,
            next,
        })
    }

    pub(super) fn read(
        view: &ICoreWebView2,
        deadline: Instant,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<Option<Self>> {
        let (tx, rx) = channel();
        let completed =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
                let _ = tx.send(status.map(|()| Self::parse(&json)));
                Ok(())
            }));
        // SAFETY: a fixed, read-only command on this STA. No arguments or result text reach the wire.
        unsafe {
            view.CallDevToolsProtocolMethod(
                &cdp_method::checked(Caller::Agent, "Page.getNavigationHistory")?,
                w!("{}"),
                &completed,
            )?
        };
        Ok(wait(&rx, deadline, poll)??)
    }
}

pub(super) fn traverse(
    view: &ICoreWebView2,
    entry: i32,
    deadline: Instant,
    poll: &mut impl FnMut() -> Result<()>,
) -> Result<bool> {
    let (tx, rx) = channel();
    let completed =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
            let accepted = status.is_ok()
                && serde_json::from_str::<serde_json::Value>(&json)
                    .is_ok_and(|v| v.as_object().is_some_and(|o| o.is_empty()));
            let _ = tx.send(accepted);
            Ok(())
        }));
    // GoBack/GoForward can skip script-created entries without a user gesture.
    // SAFETY: the STA selects only the adjacent ID read from this view's own history.
    let params = HSTRING::from(serde_json::json!({ "entryId": entry }).to_string());
    unsafe {
        view.CallDevToolsProtocolMethod(
            &cdp_method::checked(Caller::Agent, "Page.navigateToHistoryEntry")?,
            &params,
            &completed,
        )?
    };
    wait(&rx, deadline, poll)
}
