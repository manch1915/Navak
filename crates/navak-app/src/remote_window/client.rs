//! Read-only client of the paired-device listener. Paths and methods are fixed here.
use std::{sync::Arc, time::Duration};

use navak_core::model::SessionState;
use navak_remote::{Clock as _, DeviceKey, SystemClock, check_code};
use navak_win::credential::{self, Secret};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url, header};
use serde_json::{Value, json};

pub(super) const PAGE_SIZE: u32 = 12;

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Server(Url);

impl Server {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let (scheme, rest) = raw.split_once("://")?;
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        // Inspect the literal authority before the URL parser normalizes dot paths,
        // empty userinfo, backslashes or embedded whitespace.
        if raw.len() > 280
            || !scheme.eq_ignore_ascii_case("https")
            || authority.is_empty()
            || authority.ends_with(':')
            || authority.contains(['/', '\\', '@', '?', '#', '%'])
            || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return None;
        }
        let url = Url::parse(raw).ok()?;
        let host = url.host_str()?;
        if url.port() == Some(0)
            || (!host.starts_with('[')
                && (host.len() > 253
                    || !host.split('.').all(|label| {
                        !label.is_empty()
                            && label.len() <= 63
                            && !label.starts_with('-')
                            && !label.ends_with('-')
                            && label
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })))
        {
            return None;
        }
        Some(Self(url))
    }

    pub(crate) fn address(&self) -> &str {
        self.0.as_str().trim_end_matches('/')
    }

    pub(super) fn target(&self) -> String {
        format!("Navak/remote-window/{}", self.address())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Problem {
    PairFirst,
    Code,
    Refused,
    Expired,
    Revoked,
    Rights,
    Offline,
    Busy,
    Protocol,
    Store,
    Forbidden,
    Changed,
    Redirect,
}

pub(super) struct Pending {
    id: String,
    proof: Secret,
    pub(super) digits: String,
    expires_at: u64,
    previous: Option<Secret>,
}

pub(super) struct Page {
    pub(super) items: Vec<(String, SessionState)>,
    pub(super) offset: u32,
    pub(super) next: Option<u32>,
}

pub(super) enum Screen {
    Compare(Arc<Pending>),
    Sessions(Page),
}

pub(super) enum Update {
    Show(Screen),
    Save(Approved),
}

pub(super) struct Approved {
    pending: Arc<Pending>,
    grant: Grant,
}

pub(super) enum Job {
    Read(u32),
    Claim(Secret),
    Check(Arc<Pending>),
    Save(Approved),
}

type Result<T> = std::result::Result<T, Problem>;

fn fixed_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn field<'a>(body: &'a Value, name: &str, len: usize) -> Result<&'a str> {
    body[name]
        .as_str()
        .filter(|s| fixed_hex(s, len))
        .ok_or(Problem::Protocol)
}

struct Grant {
    id: String,
    cookie: Secret,
    proof: Secret,
}

impl Grant {
    fn encode(&self, server: &Server) -> Result<Secret> {
        Ok(Secret::from(format!(
            "{}\n{}\n{}\n{}",
            server.address(),
            self.id,
            self.cookie.expose_str().ok_or(Problem::Store)?,
            self.proof.expose_str().ok_or(Problem::Store)?
        )))
    }

    fn decode(server: &Server, secret: &Secret) -> Result<Self> {
        let mut lines = secret.expose_str().ok_or(Problem::Store)?.split('\n');
        let (Some(origin), Some(id), Some(cookie), Some(proof), None) = (
            lines.next(),
            lines.next(),
            lines.next(),
            lines.next(),
            lines.next(),
        ) else {
            return Err(Problem::Store);
        };
        if origin != server.address() || ![id, cookie, proof].iter().all(|s| fixed_hex(s, 32)) {
            return Err(Problem::Store);
        }
        Ok(Self {
            id: id.into(),
            cookie: Secret::from(cookie.to_owned()),
            proof: Secret::from(proof.to_owned()),
        })
    }

    fn authorize(&self, req: RequestBuilder) -> Result<RequestBuilder> {
        fn sensitive(text: &str) -> Result<header::HeaderValue> {
            let mut v = header::HeaderValue::from_str(text).map_err(|_| Problem::Store)?;
            v.set_sensitive(true);
            Ok(v)
        }
        let cookie = self.cookie.expose_str().ok_or(Problem::Store)?;
        Ok(req
            .header(
                header::COOKIE,
                sensitive(&format!("navak_device={cookie}"))?,
            )
            .header(
                "x-navak-device-proof",
                sensitive(self.proof.expose_str().ok_or(Problem::Store)?)?,
            ))
    }
}

pub(super) struct Connection {
    server: Server,
    http: Client,
}

impl Connection {
    pub(super) fn open(server: Server) -> Result<Self> {
        let builder = navak_update::http_client_builder(&Default::default());
        #[cfg(test)]
        let builder = super::scene::fixture_tls(&server, builder);
        Self::with_builder(server, builder)
    }

    fn with_builder(server: Server, builder: reqwest::ClientBuilder) -> Result<Self> {
        let http = builder
            .https_only(true)
            .no_proxy()
            .referer(false)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| Problem::Offline)?;
        Ok(Self { server, http })
    }

    fn request(
        &self,
        method: Method,
        path: &'static str,
        pairing_id: Option<&str>,
    ) -> RequestBuilder {
        let mut url = self.server.0.clone();
        url.set_path(path);
        if let Some(id) = pairing_id {
            url.query_pairs_mut().append_pair("id", id);
        }
        self.http
            .request(method, url)
            .header(header::ORIGIN, self.server.address())
            .header(header::CACHE_CONTROL, "no-store")
    }

    fn post(&self, path: &'static str, body: Value) -> RequestBuilder {
        self.request(Method::POST, path, None)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
    }

    pub(super) async fn run(&self, job: Job, open: &super::Lifetime) -> Result<Update> {
        let live = || open.open();
        if !live() {
            return Err(Problem::Changed);
        }
        match job {
            Job::Read(offset) => {
                let saved = credential::read(&self.server.target())
                    .map_err(|_| Problem::Store)?
                    .ok_or(Problem::PairFirst)?;
                let grant = Grant::decode(&self.server, &saved)?;
                self.verify(&grant).await?;
                self.page(&grant, offset).await.map(Screen::Sessions)
            }
            Job::Save(approved) => {
                let stored = open
                    .save(
                        &self.server.target(),
                        approved.pending.previous.as_ref(),
                        &approved.grant.encode(&self.server)?,
                    )
                    .map_err(|_| Problem::Store)?;
                if !stored {
                    return Err(Problem::Changed);
                }
                self.page(&approved.grant, 0).await.map(Screen::Sessions)
            }
            Job::Claim(code) => self.claim(code).await.map(|p| Screen::Compare(Arc::new(p))),
            Job::Check(p) => {
                if SystemClock.now() >= p.expires_at {
                    return Err(Problem::Expired);
                }
                let proof = p.proof.expose_str().ok_or(Problem::Protocol)?;
                let mut secret =
                    header::HeaderValue::from_str(proof).map_err(|_| Problem::Protocol)?;
                secret.set_sensitive(true);
                let req = self
                    .request(Method::GET, "/v1/pair/status", Some(&p.id))
                    .header("x-claim-secret", secret);
                let (_, body) = receive(req).await?;
                match body["state"].as_str() {
                    Some("awaiting_confirmation") => Ok(Screen::Compare(p)),
                    Some("refused") => Err(Problem::Refused),
                    Some("expired") => Err(Problem::Expired),
                    Some("confirmed") => {
                        if !live() {
                            return Err(Problem::Changed);
                        }
                        let grant = self.finish(&p).await?;
                        self.verify(&grant).await?;
                        return Ok(Update::Save(Approved { pending: p, grant }));
                    }
                    _ => Err(Problem::Protocol),
                }
            }
        }
        .map(Update::Show)
    }

    async fn claim(&self, code: Secret) -> Result<Pending> {
        let code = code
            .expose_str()
            .filter(|s| fixed_hex(s, 32))
            .ok_or(Problem::Code)?;
        let previous = credential::read(&self.server.target()).map_err(|_| Problem::Store)?;
        let key = DeviceKey::ephemeral().ok_or(Problem::Protocol)?;
        let digits = check_code(code, &key);
        let payload = json!({"code":code,"name":"Navak Desktop","key_hex":key});
        let (_, body) = receive(self.post("/v1/pair/claim", payload)).await?;
        if body["check_code"] != digits {
            return Err(Problem::Protocol);
        }
        let now = SystemClock.now();
        let expires_at = body["expires_at"]
            .as_u64()
            .ok_or(Problem::Protocol)?
            .min(now.saturating_add(300_000));
        if expires_at <= now {
            return Err(Problem::Expired);
        }
        Ok(Pending {
            id: field(&body, "pairing_id", 32)?.into(),
            proof: Secret::from(field(&body, "claim_secret", 64)?.to_owned()),
            digits,
            expires_at,
            previous,
        })
    }

    async fn finish(&self, p: &Pending) -> Result<Grant> {
        let proof = p.proof.expose_str().ok_or(Problem::Protocol)?;
        let (headers, body) = receive(self.post(
            "/v1/pair/finish",
            json!({"pairing_id":p.id,"claim_secret":proof}),
        ))
        .await?;
        let mut cookies = headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .filter_map(|s| s.split(';').next()?.strip_prefix("navak_device="));
        let cookie = cookies
            .next()
            .filter(|s| fixed_hex(s, 32))
            .ok_or(Problem::Protocol)?;
        if cookies.next().is_some() {
            return Err(Problem::Protocol);
        }
        Ok(Grant {
            id: field(&body, "device_id", 32)?.into(),
            cookie: Secret::from(cookie.to_owned()),
            proof: Secret::from(field(&body, "origin_proof", 32)?.to_owned()),
        })
    }

    async fn verify(&self, grant: &Grant) -> Result<()> {
        let hello = json!({"id":1, "method":"hello","params":{
            "protocol_version":navak_ipc::PROTOCOL_VERSION,"client_name":"navak-app","client_version":env!("CARGO_PKG_VERSION")}});
        let req = grant.authorize(self.post("/v1/device", hello))?;
        let (_, reply) = receive(req).await?;
        verify_device(&reply, &grant.id)
    }

    async fn page(&self, grant: &Grant, offset: u32) -> Result<Page> {
        let req = self
            .post("/v1/read", json!({"offset":offset,"limit":PAGE_SIZE}))
            .header("x-navak-method", "sessions.list");
        let (_, body) = receive(grant.authorize(req)?).await?;
        Page::parse(offset, &body)
    }
}

fn verify_device(reply: &Value, id: &str) -> Result<()> {
    let version = serde_json::from_value(reply["result"]["protocol_version"].clone())
        .map_err(|_| Problem::Protocol)?;
    if reply["id"] != 1 || !navak_ipc::PROTOCOL_VERSION.is_compatible_with(version) {
        return Err(Problem::Protocol);
    }
    let info = &reply["result"]["device"];
    if info["device_id"] != id {
        return Err(Problem::Protocol);
    }
    if info["scopes"] != json!(["read"]) {
        return Err(Problem::Rights);
    }
    Ok(())
}

impl Page {
    fn parse(offset: u32, body: &Value) -> Result<Self> {
        if offset > 100_000 {
            return Err(Problem::Protocol);
        }
        let rows = body["sessions"]
            .as_array()
            .filter(|r| r.len() <= PAGE_SIZE as usize)
            .ok_or(Problem::Protocol)?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let title = row["title"].as_str().ok_or(Problem::Protocol)?;
            let state =
                serde_json::from_value(row["state"].clone()).map_err(|_| Problem::Protocol)?;
            items.push((navak_app::requests::display::label(title, 256), state));
        }
        let next = match body.get("next_offset") {
            Some(Value::Null) => None,
            Some(value)
                if value.as_u64() == Some(u64::from(offset) + u64::from(PAGE_SIZE))
                    && rows.len() == PAGE_SIZE as usize
                    && offset + PAGE_SIZE <= 100_000 =>
            {
                Some(offset + PAGE_SIZE)
            }
            _ => return Err(Problem::Protocol),
        };
        Ok(Self {
            items,
            offset,
            next,
        })
    }
}

async fn receive(req: RequestBuilder) -> Result<(header::HeaderMap, Value)> {
    let mut reply: Response = req.send().await.map_err(|_| Problem::Offline)?;
    match reply.status() {
        StatusCode::OK => {}
        status if status.is_redirection() => return Err(Problem::Redirect),
        StatusCode::UNAUTHORIZED => return Err(Problem::Revoked),
        StatusCode::FORBIDDEN => return Err(Problem::Forbidden),
        StatusCode::NOT_FOUND if reply.url().path().starts_with("/v1/pair/") => {
            return Err(Problem::Code);
        }
        StatusCode::TOO_MANY_REQUESTS | StatusCode::CONFLICT => return Err(Problem::Busy),
        status if status.is_server_error() => return Err(Problem::Offline),
        _ => return Err(Problem::Protocol),
    }
    if reply
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .and_then(|t| t.split(';').next())
        != Some("application/json")
    {
        return Err(Problem::Protocol);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(|_| Problem::Offline)? {
        if chunk.len() > 32 * 1024 - bytes.len() {
            return Err(Problem::Protocol);
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = serde_json::from_slice(&bytes).map_err(|_| Problem::Protocol)?;
    Ok((std::mem::take(reply.headers_mut()), body))
}

#[cfg(test)]
mod tests;
