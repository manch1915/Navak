//! Credential-free HTTPS GETs for an already verified plugin invocation.
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use navak_plugins::http_fetch::{FetchAnswer, MAX_BODY_BYTES, MAX_URL_BYTES, permitted_url};
use navak_win::offline_tls::ServerTrust;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING, LOCATION};
use reqwest::{Client, Response, StatusCode, Url};

mod tls;

const MAX_REDIRECTS: usize = 5;
const MAX_ADDRESSES: usize = 64;

/// The gate checks the original invocation and its current permission for the
/// supplied DNS name. It must stay revoked if a later installation is approved.
pub(super) async fn fetch<F, Fut>(
    url: &str,
    hosts: &[String],
    deadline: Instant,
    permit: F,
) -> FetchAnswer
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = bool>,
{
    #[cfg(test)]
    if let Ok(fixture) = super::installed_http::ACTIVE.try_with(Arc::clone) {
        return fetch_with(&*fixture, url, hosts, deadline, permit).await;
    }
    fetch_with(&Internet, url, hosts, deadline, permit).await
}

#[cfg(test)]
impl Network for super::installed_http::Fixture {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, FetchAnswer> {
        self.resolve_local(host, port)
    }

    fn trust(&self) -> ServerTrust {
        self.trust.clone()
    }
}

trait Network {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, FetchAnswer>;

    fn trust(&self) -> ServerTrust {
        ServerTrust::windows()
    }
}

struct Internet;

impl Network for Internet {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, FetchAnswer> {
        // An absolute DNS query cannot acquire a local search suffix. The
        // original URL still supplies Host, TLS SNI and the certificate name.
        let absolute = format!("{host}.");
        let answers = tokio::net::lookup_host((absolute.as_str(), port))
            .await
            .map_err(|_| FetchAnswer::Unavailable)?;
        approved_addresses(answers, port, public_address)
    }
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && a != 0
                && a < 224
                && !matches!(
                    (a, b, c),
                    (100, 64..=127, _) | (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _)
                )
        }
        IpAddr::V6(ip) => {
            let [a, b, _, _, interface, suffix, _, _] = ip.segments();
            // Only global unicast. This also excludes mapped/compatible IPv4,
            // ULA, link-local, multicast and the well-known NAT64 prefixes.
            (0x2000..0x4000).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002 | 0x3ffe, _) | (0x3fff, 0..=0xfff)
                )
                && !matches!((interface, suffix), (0 | 0x0200, 0x5efe))
        }
    }
}

fn approved_addresses(
    answers: impl IntoIterator<Item = SocketAddr>,
    port: u16,
    allowed: impl Fn(IpAddr) -> bool,
) -> Result<Vec<SocketAddr>, FetchAnswer> {
    let mut result = Vec::new();
    for (i, address) in answers.into_iter().enumerate() {
        if i >= MAX_ADDRESSES {
            return Err(FetchAnswer::Limit);
        }
        if address.port() != port
            || !allowed(address.ip())
            || matches!(address, SocketAddr::V6(v6) if v6.scope_id() != 0)
        {
            return Err(FetchAnswer::Denied);
        }
        if !result.contains(&address) {
            result.push(address);
        }
    }
    if result.is_empty() {
        Err(FetchAnswer::Unavailable)
    } else {
        Ok(result)
    }
}

struct Pinned {
    host: String,
    addresses: Vec<SocketAddr>,
}

impl Resolve for Pinned {
    fn resolve(&self, name: Name) -> Resolving {
        let addresses = (name.as_str() == self.host).then(|| self.addresses.clone());
        Box::pin(async move {
            let addresses = addresses
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::PermissionDenied))?;
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn checked(raw: &str, hosts: &[String]) -> Result<Url, FetchAnswer> {
    if raw.len() > MAX_URL_BYTES {
        return Err(FetchAnswer::Limit);
    }
    let url = permitted_url(raw, hosts).ok_or(FetchAnswer::Denied)?;
    let host = url.domain().ok_or(FetchAnswer::Denied)?;
    if url.port() == Some(0)
        || !host.contains('.')
        || host.ends_with('.')
        || ["localhost", "local", "localdomain", "internal", "home.arpa"]
            .iter()
            .any(|zone| {
                host == *zone
                    || host
                        .strip_suffix(zone)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            })
    {
        return Err(FetchAnswer::Denied);
    }
    Ok(url)
}

fn redirect(current: &Url, response: &Response, hosts: &[String]) -> Result<Url, FetchAnswer> {
    let mut locations = response.headers().get_all(LOCATION).iter();
    let first = locations.next().ok_or(FetchAnswer::Unavailable)?;
    if locations.next().is_some() {
        return Err(FetchAnswer::Unavailable);
    }
    if first.as_bytes().len() > MAX_URL_BYTES {
        return Err(FetchAnswer::Limit);
    }
    let raw = first.to_str().map_err(|_| FetchAnswer::Denied)?;
    if raw.is_empty()
        || raw.trim() != raw
        || raw.contains('\\')
        || raw.bytes().any(|b| b.is_ascii_control())
    {
        return Err(FetchAnswer::Denied);
    }
    if raw.starts_with("//") {
        return checked(&format!("https:{raw}"), hosts);
    }
    if Url::parse(raw).is_ok() {
        return checked(raw, hosts);
    }
    let next = current.join(raw).map_err(|_| FetchAnswer::Denied)?;
    checked(next.as_str(), hosts)
}

async fn read_text(mut response: Response) -> Result<String, FetchAnswer> {
    if !response.status().is_success()
        || response
            .headers()
            .get_all(CONTENT_ENCODING)
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(FetchAnswer::Unavailable);
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_BODY_BYTES as u64)
    {
        return Err(FetchAnswer::Limit);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| FetchAnswer::Unavailable)?
    {
        if chunk.len() > MAX_BODY_BYTES - body.len() {
            return Err(FetchAnswer::Limit);
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| FetchAnswer::Unavailable)
}

async fn fetch_with<F, Fut>(
    net: &impl Network,
    raw: &str,
    hosts: &[String],
    deadline: Instant,
    permit: F,
) -> FetchAnswer
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = bool>,
{
    let gate = |host: String| async {
        if Instant::now() >= deadline {
            return Err(FetchAnswer::Unavailable);
        }
        if !permit(host).await {
            return Err(FetchAnswer::Denied);
        }
        if Instant::now() >= deadline {
            return Err(FetchAnswer::Unavailable);
        }
        Ok(())
    };
    let request = async {
        let mut url = checked(raw, hosts)?;
        for hop in 0..=MAX_REDIRECTS {
            let host = url.domain().ok_or(FetchAnswer::Denied)?.to_owned();
            let port = url.port_or_known_default().ok_or(FetchAnswer::Denied)?;
            gate(host.clone()).await?;
            let addresses = net.resolve(&host, port).await?;
            let client = Client::builder()
                .tls_backend_preconfigured(tls::config(net.trust())?)
                .https_only(true)
                .no_proxy()
                .referer(false)
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .http1_only()
                .pool_max_idle_per_host(0)
                .no_brotli()
                .no_deflate()
                .no_gzip()
                .no_zstd()
                .dns_resolver(Arc::new(Pinned {
                    host: host.clone(),
                    addresses: addresses.clone(),
                }))
                .build()
                .map_err(|_| FetchAnswer::Unavailable)?;
            gate(host.clone()).await?;
            let response = client
                .get(url.clone())
                .header(ACCEPT_ENCODING, "identity")
                .send()
                .await
                .map_err(|_| FetchAnswer::Unavailable)?;
            if !response
                .remote_addr()
                .is_some_and(|peer| addresses.contains(&peer))
            {
                return Err(FetchAnswer::Denied);
            }
            if matches!(
                response.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                if hop == MAX_REDIRECTS {
                    return Err(FetchAnswer::Limit);
                }
                url = redirect(&url, &response, hosts)?;
                continue;
            }
            let text = read_text(response).await?;
            gate(host).await?;
            return Ok(text);
        }
        Err(FetchAnswer::Limit)
    };
    match tokio::time::timeout_at(deadline.into(), request).await {
        Ok(Ok(text)) => FetchAnswer::Body { text },
        Ok(Err(reason)) => reason,
        Err(_) => FetchAnswer::Unavailable,
    }
}

#[cfg(test)]
mod tests;
