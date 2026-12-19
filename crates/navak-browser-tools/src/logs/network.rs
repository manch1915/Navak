use std::collections::{HashSet, VecDeque, hash_map::RandomState};
use std::fmt::Write as _;
use std::hash::BuildHasher;

use serde_json::Value;
use url::Url;

use super::{NETWORK_CAPACITY, URL_CHARS};
use crate::markers::clip;
use crate::policy::{SitePolicy, Verdict};
use crate::tab::TabContext;

#[derive(Debug)]
struct ResourceUrl(String);

impl ResourceUrl {
    fn parse(value: &Value) -> Option<Self> {
        let raw = value.as_str()?;
        if raw.len() > 16_384 {
            return None;
        }
        let mut url = Url::parse(raw).ok()?;
        if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
            return None;
        }
        url.set_username("").ok()?;
        url.set_password(None).ok()?;
        url.set_query(None);
        url.set_fragment(None);
        // Never shorten the path supplied to SitePolicy.
        (url.as_str().len() <= 2048).then(|| Self(url.into()))
    }

    fn allowed(&self, policy: &SitePolicy, ctx: &TabContext) -> bool {
        policy.check(&self.0, &ctx.session, ctx.autonomous) == Verdict::Allow
    }
}

#[derive(Debug)]
pub(crate) struct NetEntry {
    id: String,
    source: ResourceUrl,
    destination: Option<ResourceUrl>,
    pub(crate) method: String,
    kind: String,
    pub(crate) status: Option<i64>,
    pub(crate) mime: String,
    pub(crate) failed: bool,
    pub(crate) request_headers: Vec<(String, String)>,
    pub(crate) response_headers: Vec<(String, String)>,
}

impl NetEntry {
    fn visible(&self, policy: &SitePolicy, ctx: &TabContext) -> bool {
        self.source.allowed(policy, ctx)
            && self
                .destination
                .as_ref()
                .is_some_and(|url| url.allowed(policy, ctx))
    }

    pub(crate) fn display_url(&self, limit: usize, mask: &navak_redact::Redactor) -> String {
        clip(&crate::diagnostics::address(&self.source.0, mask), limit)
    }
}

// Keep fixed-size fingerprints beyond ring eviction and navigation. A collision
// only suppresses a request. At the budget, new ids stay unavailable for this tab.
const ID_BUDGET: usize = 16_384;

#[derive(Debug, Default)]
pub(crate) struct NetworkLog {
    entries: VecDeque<NetEntry>,
    seen: HashSet<u64>,
    hash: RandomState,
}

fn media_type(value: &str) -> Option<&'static str> {
    let essence = value.split(';').next()?.trim();
    const TYPES: &[&str] = &[
        "*/*",
        "application/*",
        "audio/*",
        "image/*",
        "text/*",
        "video/*",
        "application/json",
        "application/ld+json",
        "application/javascript",
        "application/pdf",
        "application/octet-stream",
        "application/wasm",
        "application/xml",
        "application/x-www-form-urlencoded",
        "multipart/form-data",
        "text/css",
        "text/csv",
        "text/event-stream",
        "text/html",
        "text/javascript",
        "text/plain",
        "text/xml",
        "image/avif",
        "image/gif",
        "image/jpeg",
        "image/png",
        "image/svg+xml",
        "image/webp",
        "audio/mpeg",
        "audio/ogg",
        "video/mp4",
        "video/webm",
        "font/woff",
        "font/woff2",
    ];
    TYPES
        .iter()
        .copied()
        .find(|ty| essence.eq_ignore_ascii_case(ty))
}

fn headers(raw: &Value) -> Vec<(String, String)> {
    const NAMES: &[&str] = &[
        "Accept",
        "Content-Type",
        "Content-Length",
        "Content-Encoding",
        "Authorization",
        "Proxy-Authorization",
        "Cookie",
        "Set-Cookie",
        "X-Api-Key",
        "X-Auth-Token",
        "X-Csrf-Token",
    ];
    let mut result = Vec::new();
    for (name, value) in raw.as_object().into_iter().flatten() {
        let Some(name) = NAMES
            .iter()
            .copied()
            .find(|known| known.eq_ignore_ascii_case(name))
        else {
            continue;
        };
        if result.iter().any(|(key, _)| key == name) {
            continue;
        }
        let value = value
            .as_str()
            .filter(|s| s.len() <= 1024)
            .unwrap_or_default();
        let safe = match name {
            "Content-Type" => media_type(value).map(str::to_owned),
            "Accept" => {
                let mut accepted = Vec::new();
                for ty in value.split(',').filter_map(media_type) {
                    if !accepted.contains(&ty) {
                        accepted.push(ty);
                    }
                }
                (!accepted.is_empty()).then(|| accepted.join(", "))
            }
            "Content-Length" => (!value.is_empty()
                && value.len() <= 16
                && value.bytes().all(|c| c.is_ascii_digit()))
            .then(|| value.to_owned()),
            "Content-Encoding" => matches!(value, "br" | "gzip" | "zstd" | "deflate" | "identity")
                .then(|| value.to_owned()),
            _ => Some("‹hidden›".to_owned()),
        };
        if let Some(value) = safe {
            result.push((name.to_owned(), value));
        }
    }
    result
}

impl NetworkLog {
    fn first_observation(&mut self, id: &str) -> bool {
        self.seen.len() < ID_BUDGET && self.seen.insert(self.hash.hash_one(id))
    }

    pub(crate) fn invalidate(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn get(&self, id: &str, policy: &SitePolicy, ctx: &TabContext) -> Option<&NetEntry> {
        self.entries
            .iter()
            .find(|e| e.id == id && e.visible(policy, ctx))
    }

    pub(crate) fn on_event(&mut self, method: &str, p: &Value) {
        let Some(id) = p["requestId"].as_str().filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
        }) else {
            return;
        };
        match method {
            "Network.requestWillBeSent" => {
                if !self.first_observation(id) {
                    self.entries.retain(|e| e.id != id);
                    return;
                }
                let r = &p["request"];
                let Some(source) = ResourceUrl::parse(&r["url"]) else {
                    return;
                };
                if !p["redirectResponse"].is_null() {
                    return;
                }
                if self.entries.len() == NETWORK_CAPACITY {
                    self.entries.pop_front();
                }
                let method = r["method"]
                    .as_str()
                    .filter(|m| {
                        matches!(
                            *m,
                            "GET"
                                | "HEAD"
                                | "POST"
                                | "PUT"
                                | "PATCH"
                                | "DELETE"
                                | "OPTIONS"
                                | "CONNECT"
                                | "TRACE"
                        )
                    })
                    .unwrap_or("OTHER");
                let kind = p["type"]
                    .as_str()
                    .filter(|k| {
                        matches!(
                            *k,
                            "Document"
                                | "Stylesheet"
                                | "Image"
                                | "Media"
                                | "Font"
                                | "Script"
                                | "TextTrack"
                                | "XHR"
                                | "Fetch"
                                | "Prefetch"
                                | "EventSource"
                                | "WebSocket"
                                | "Manifest"
                                | "SignedExchange"
                                | "Ping"
                                | "CSPViolationReport"
                                | "Preflight"
                        )
                    })
                    .unwrap_or("Other");
                self.entries.push_back(NetEntry {
                    id: id.into(),
                    source,
                    destination: None,
                    method: method.into(),
                    kind: kind.into(),
                    status: None,
                    mime: String::new(),
                    failed: false,
                    request_headers: headers(&r["headers"]),
                    response_headers: Vec::new(),
                });
            }
            "Network.responseReceived" => {
                let Some(index) = self.entries.iter().position(|e| e.id == id) else {
                    self.first_observation(id);
                    return;
                };
                let r = &p["response"];
                match ResourceUrl::parse(&r["url"]) {
                    Some(url) if self.entries[index].destination.is_none() => {
                        let e = &mut self.entries[index];
                        e.destination = Some(url);
                        e.status = r["status"].as_i64().filter(|s| (0..=599).contains(s));
                        e.mime = r["mimeType"]
                            .as_str()
                            .filter(|s| s.len() <= 1024)
                            .and_then(media_type)
                            .unwrap_or_default()
                            .into();
                        e.response_headers = headers(&r["headers"]);
                    }
                    _ => {
                        self.entries.remove(index);
                    }
                }
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
                    e.failed |= method == "Network.loadingFailed";
                } else {
                    self.first_observation(id);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn list(
        &self,
        policy: &SitePolicy,
        ctx: &TabContext,
        limit: usize,
        only_failed: bool,
        mask: &navak_redact::Redactor,
    ) -> String {
        let rows: Vec<_> = self
            .entries
            .iter()
            .filter(|e| {
                e.visible(policy, ctx)
                    && mask.find(&e.id).is_empty()
                    && (!only_failed || e.failed || e.status.is_some_and(|s| s >= 400))
            })
            .collect();
        let skip = rows.len().saturating_sub(limit);
        let mut out = String::new();
        if skip > 0 {
            let _ = writeln!(out, "[{skip} older requests not shown]");
        }
        for e in rows.into_iter().skip(skip) {
            let status = if e.failed {
                "failed".into()
            } else {
                e.status.map_or("unknown".into(), |s| s.to_string())
            };
            let _ = writeln!(
                out,
                "{} {} {} {} {}",
                e.id,
                e.method,
                status,
                e.kind,
                e.display_url(URL_CHARS, mask)
            );
        }
        out
    }
}
