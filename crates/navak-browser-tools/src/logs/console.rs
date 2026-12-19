//! Console payloads are accepted only for the confirmed main document's default world.
use std::collections::{HashSet, VecDeque};
use std::fmt::Write as _;

use navak_redact::{LiveRedactor, is_secret_key};
use serde_json::Value;

use super::{CONSOLE_CAPACITY, LINE_CHARS};
use crate::markers::{MAX_OUTPUT_BYTES, clip, wrap_page_data};
use crate::{SitePolicy, TabContext, Verdict};

const INPUT_BYTES: usize = 8192;
const HIDDEN: &str = "‹hidden›";

#[derive(PartialEq)]
pub(crate) struct ConsoleFrame {
    id: String,
    loader: String,
    origin: String,
}

fn identifier(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty() && s.len() <= 256)
}

impl ConsoleFrame {
    pub(crate) fn from_frame(frame: &Value, address: &str) -> Option<Self> {
        let base = frame["url"].as_str()?;
        let fragment = frame.get("urlFragment").map_or(Some(""), Value::as_str)?;
        if address.len() > 16_384 || address.strip_prefix(base) != Some(fragment) {
            return None;
        }
        Self::from_event(frame)
    }

    pub(crate) fn reached_network_idle(&self, event: &Value) -> bool {
        event["name"].as_str() == Some("networkIdle")
            && identifier(&event["frameId"]) == Some(self.id.as_str())
            && identifier(&event["loaderId"]) == Some(self.loader.as_str())
    }

    pub(crate) fn from_event(frame: &Value) -> Option<Self> {
        let base = frame["url"].as_str()?;
        if frame.get("parentId").is_some() || base.len() > 16_384 {
            return None;
        }
        let parsed = url::Url::parse(base).ok()?;
        let origin = parsed.origin().ascii_serialization();
        if !matches!(parsed.scheme(), "https" | "http")
            || origin == "null"
            || frame["securityOrigin"].as_str() != Some(&origin)
        {
            return None;
        }
        Some(Self {
            id: identifier(&frame["id"])?.into(),
            loader: identifier(&frame["loaderId"])?.into(),
            origin,
        })
    }
}

struct ConsoleEntry {
    level: &'static str,
    text: String,
}

#[derive(Default)]
pub(crate) struct ConsoleLog {
    frame: Option<ConsoleFrame>,
    entry: Option<i32>,
    context: Option<i64>,
    // Numeric ids in payload events have no uniqueId. Never trust one observed twice.
    seen: HashSet<i64>,
    entries: VecDeque<ConsoleEntry>,
    policy: Option<SitePolicy>,
    generation: u64,
}

impl ConsoleLog {
    pub(crate) fn history_event(&mut self, frame_id: &Value) {
        if frame_id
            .as_str()
            .is_none_or(|id| self.frame.as_ref().is_some_and(|f| f.id == id))
        {
            self.invalidate_history();
        }
    }

    pub(crate) fn invalidate_history(&mut self) {
        self.entries.clear();
        self.entry = None;
    }

    pub(crate) fn frame_changed(&mut self, frame: Option<ConsoleFrame>) {
        self.invalidate_history();
        self.context = None;
        self.frame = frame;
    }

    pub(crate) fn frame_detached(&mut self, id: &Value) {
        if id
            .as_str()
            .is_none_or(|id| self.frame.as_ref().is_some_and(|f| f.id == id))
        {
            self.frame_changed(None);
        }
    }

    pub(crate) fn confirm(&mut self, frame: Option<ConsoleFrame>, entry: Option<i32>) -> bool {
        let changed = self.frame != frame || self.entry != entry;
        if self.frame != frame || frame.is_none() {
            self.frame_changed(frame);
        }
        if self.entry != entry {
            self.entries.clear();
        }
        self.entry = entry;
        changed
    }

    pub(crate) fn authorize(&mut self, policy: &SitePolicy, masks: Option<&LiveRedactor>) {
        let generation = masks.map_or(0, |m| m.known().generation());
        if self.generation != generation {
            self.invalidate_history();
            self.generation = generation;
        }
        if self.policy.as_ref() != Some(policy) {
            self.invalidate_history();
            self.policy = Some(policy.clone());
        }
    }

    pub(crate) fn on_event(
        &mut self,
        method: &str,
        p: &Value,
        policy: Option<&SitePolicy>,
        tab: &TabContext,
        address: &str,
        masks: Option<&LiveRedactor>,
    ) {
        match method {
            "Runtime.executionContextsCleared" => {
                self.context = None;
                self.entries.clear();
            }
            "Runtime.executionContextDestroyed" => {
                if p["executionContextId"]
                    .as_i64()
                    .is_none_or(|id| self.context == Some(id))
                {
                    self.context = None;
                    self.entries.clear();
                }
            }
            "Runtime.executionContextCreated" => {
                let c = &p["context"];
                let Some(id) = c["id"].as_i64().filter(|id| *id > 0) else {
                    return;
                };
                let fresh = self.seen.len() < 16_384 && self.seen.insert(id);
                if self.context == Some(id) {
                    self.context = None;
                    self.entries.clear();
                }
                let aux = &c["auxData"];
                if let Some(frame) = &self.frame
                    && aux["frameId"].as_str() == Some(&frame.id)
                    && aux["isDefault"].as_bool() == Some(true)
                    && aux["type"].as_str() == Some("default")
                {
                    self.entries.clear();
                    self.context = (fresh
                        && identifier(&c["uniqueId"]).is_some()
                        && c["origin"].as_str() == Some(&frame.origin))
                    .then_some(id);
                }
            }
            "Runtime.consoleAPICalled" | "Runtime.exceptionThrown" => {
                let (Some(context), Some(policy), Some(masks)) = (self.context, policy, masks)
                else {
                    return;
                };
                if self.frame.is_none()
                    || self.entry.is_none()
                    || policy.check(address, &tab.session, tab.autonomous) != Verdict::Allow
                    || p.get("context").is_some()
                {
                    return;
                }
                let exception = method == "Runtime.exceptionThrown";
                let event = if exception { &p["exceptionDetails"] } else { p };
                if event["executionContextId"].as_i64() != Some(context)
                    || !sources_allowed(event, policy, tab)
                {
                    return;
                }
                let generation = self.generation;
                let (level, text) = if exception {
                    ("error", "Uncaught exception".to_owned())
                } else {
                    let level = match p["type"].as_str() {
                        Some("error" | "assert") => "error",
                        Some("warning") => "warning",
                        Some("log" | "info") => "info",
                        Some("debug") => "debug",
                        _ => return,
                    };
                    let Some(text) = message(&p["args"], &masks.get()) else {
                        return;
                    };
                    (level, text)
                };
                masks.known().at_generation(generation, |_| {
                    if self.entries.len() == CONSOLE_CAPACITY {
                        self.entries.pop_front();
                    }
                    self.entries.push_back(ConsoleEntry { level, text });
                });
            }
            _ => {}
        }
    }

    pub(crate) fn read_new(
        &mut self,
        min: &str,
        limit: usize,
        masks: Option<&LiveRedactor>,
    ) -> String {
        let empty = || wrap_page_data("(no new messages)\n", MAX_OUTPUT_BYTES);
        let rank = |level: &str| match level {
            "error" => 3,
            "warning" | "warn" => 2,
            _ => 1,
        };
        let pending = std::mem::take(&mut self.entries);
        let eligible: Vec<_> = pending
            .into_iter()
            .filter(|e| rank(e.level) >= rank(min))
            .collect();
        if eligible.is_empty() {
            return empty();
        }
        let skipped = eligible.len().saturating_sub(limit);
        let mut text = String::new();
        if skipped != 0 {
            let _ = writeln!(text, "[{skipped} earlier messages not shown]");
        }
        for entry in &eligible[skipped..] {
            let _ = writeln!(text, "[{}] {}", entry.level, entry.text);
        }
        let result = wrap_page_data(&text, MAX_OUTPUT_BYTES);
        masks
            .and_then(|m| m.known().at_generation(self.generation, |_| result))
            .unwrap_or_else(empty)
    }
}

fn sources_allowed(event: &Value, policy: &SitePolicy, tab: &TabContext) -> bool {
    let allowed = |v: &Value| {
        v.as_str().is_some_and(|s| {
            s.len() <= 16_384
                && (s.starts_with("http://") || s.starts_with("https://"))
                && policy.check(s, &tab.session, tab.autonomous) == Verdict::Allow
        })
    };
    if event.get("url").is_some_and(|v| !allowed(v)) {
        return false;
    }
    let mut stack = event.get("stackTrace");
    let mut remaining = 64;
    for _ in 0..8 {
        let Some(s) = stack else { return true };
        let Some(frames) = s["callFrames"].as_array() else {
            return false;
        };
        if s.get("parentId").is_some()
            || frames.len() > remaining
            || !frames.iter().all(|f| allowed(&f["url"]))
        {
            return false;
        }
        remaining -= frames.len();
        stack = s.get("parent");
    }
    stack.is_none()
}

fn message(args: &Value, mask: &navak_redact::Redactor) -> Option<String> {
    let args = args.as_array()?;
    if args.is_empty() || args.len() > 32 {
        return None;
    }
    // Bound the entire projection before making even the first copy. Never traverse
    // object properties, previews, descriptions, accessor output or unserializableValue.
    let mut bytes = args.len() - 1;
    for arg in args {
        let fields = arg.as_object()?;
        if fields.len() > 3
            || fields
                .keys()
                .any(|k| !matches!(k.as_str(), "type" | "value" | "description"))
        {
            return None;
        }
        // Charge even the optional primitive description, without rendering it.
        let description = arg.get("description").map_or(Some(""), Value::as_str)?;
        bytes = bytes.checked_add(description.len())?.checked_add(48)?;
        let len = match (arg["type"].as_str(), &arg["value"]) {
            (Some("string"), Value::String(s)) => s.len(),
            (Some("number"), Value::Number(_)) => 32,
            (Some("boolean"), Value::Bool(_)) => 5,
            _ => return None,
        };
        bytes = bytes.checked_add(len)?;
        if bytes > INPUT_BYTES {
            return None;
        }
    }
    let sensitive = |s: &str| {
        s.contains("//")
            || s.contains(['?', '#', '@', '\\'])
            || s.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-')))
                .any(|part| {
                    is_secret_key(part)
                        || [
                            "username",
                            "user",
                            "login",
                            "email",
                            "e-mail",
                            "cvv",
                            "cvc",
                            "cc-number",
                            "card_number",
                        ]
                        .iter()
                        .any(|key| part.eq_ignore_ascii_case(key))
                })
            || is_secret_key(s)
            || !mask.find(s).is_empty()
            || s.split_whitespace().any(|w| {
                ["data:", "javascript:", "file:", "mailto:", "blob:"]
                    .iter()
                    .any(|scheme| {
                        w.get(..scheme.len())
                            .is_some_and(|p| p.eq_ignore_ascii_case(scheme))
                    })
            })
    };
    let mut spaced = String::with_capacity(bytes);
    let mut compact = String::with_capacity(bytes);
    for (i, arg) in args.iter().enumerate() {
        if i != 0 {
            spaced.push(' ');
        }
        let start = spaced.len();
        match &arg["value"] {
            Value::String(s) => {
                if args.len() > 1 && sensitive(s) {
                    return Some(HIDDEN.to_owned());
                }
                spaced.push_str(s);
            }
            v => spaced.push_str(&v.to_string()),
        }
        compact.push_str(&spaced[start..]);
    }
    if sensitive(&spaced) || (args.len() > 1 && sensitive(&compact)) {
        return Some(HIDDEN.to_owned());
    }
    Some(clip(&spaced, LINE_CHARS))
}
