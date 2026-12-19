//! Which headers cross the relay, in each direction.
//!
//! Both directions use a closed list of names and name prefixes; everything else stays
//! behind. Towards the provider that drops the client's own credentials (`authorization`,
//! `x-api-key`), cookies, proxy headers, `host`, hop-by-hop headers and anything a program
//! the CLI started might add. Within the listed prefixes values pass as they are: the CLI's
//! `anthropic-beta` values and its other `anthropic-*` headers are open lists, and new
//! features arrive as new values. Towards the client it drops `set-cookie`, `location` and
//! hop-by-hop headers, and keeps what the CLI's retries read.

use http::HeaderMap;

/// Request headers passed to the provider by exact name.
const TO_PROVIDER: [&str; 5] = [
    "content-type",
    "content-encoding",
    "accept",
    "accept-encoding",
    "user-agent",
];

/// Request headers passed to the provider by name prefix.
const TO_PROVIDER_PREFIXES: [&str; 3] = ["anthropic-", "x-claude-code-", "x-stainless-"];

/// Response headers passed back to the client by exact name.
const TO_CLIENT: [&str; 7] = [
    "content-type",
    "content-encoding",
    "content-length",
    "retry-after",
    "x-should-retry",
    "request-id",
    "x-request-id",
];

/// Response headers passed back to the client by name prefix.
const TO_CLIENT_PREFIXES: [&str; 3] = ["anthropic-", "openai-", "x-ratelimit-"];

/// The client's headers that go on to the provider. The key header is added by the caller.
pub(crate) fn to_provider(incoming: &HeaderMap) -> HeaderMap {
    pick(incoming, &TO_PROVIDER, &TO_PROVIDER_PREFIXES)
}

/// The provider's headers that go back to the client.
pub(crate) fn to_client(upstream: &HeaderMap) -> HeaderMap {
    pick(upstream, &TO_CLIENT, &TO_CLIENT_PREFIXES)
}

/// `HeaderName`s are always lower case, so plain comparisons are enough.
fn pick(from: &HeaderMap, names: &[&str], prefixes: &[&str]) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in from {
        let text = name.as_str();
        if names.contains(&text) || prefixes.iter().any(|prefix| text.starts_with(prefix)) {
            out.append(name.clone(), value.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    fn map(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    fn names(map: &HeaderMap) -> Vec<&str> {
        map.iter().map(|(name, _)| name.as_str()).collect()
    }

    #[test]
    fn to_provider_should_keep_only_listed_headers() {
        let incoming = map(&[
            ("host", "127.0.0.1:1"),
            ("authorization", "Bearer skr1_x"),
            ("x-api-key", "skr1_x"),
            ("cookie", "a=b"),
            ("proxy-authorization", "Basic x"),
            ("connection", "keep-alive, x-secret"),
            ("keep-alive", "timeout=5"),
            ("te", "trailers"),
            ("trailer", "x"),
            ("transfer-encoding", "chunked"),
            ("upgrade", "websocket"),
            ("content-length", "2"),
            ("x-secret", "1"),
            ("forwarded", "for=1"),
            ("content-type", "application/json"),
            ("content-encoding", "gzip"),
            ("accept", "text/event-stream"),
            ("accept-encoding", "gzip"),
            ("user-agent", "claude-cli/2"),
            ("anthropic-version", "2023-06-01"),
            ("anthropic-beta", "a-1,b-2"),
            ("anthropic-beta", "c-3"),
            ("x-claude-code-session-id", "s"),
            ("x-stainless-retry-count", "0"),
        ]);
        let out = to_provider(&incoming);
        assert_eq!(
            names(&out),
            [
                "content-type",
                "content-encoding",
                "accept",
                "accept-encoding",
                "user-agent",
                "anthropic-version",
                "anthropic-beta",
                "anthropic-beta",
                "x-claude-code-session-id",
                "x-stainless-retry-count",
            ]
        );
        let betas: Vec<&[u8]> = out
            .get_all("anthropic-beta")
            .iter()
            .map(HeaderValue::as_bytes)
            .collect();
        assert_eq!(betas, [&b"a-1,b-2"[..], b"c-3"]);
    }

    #[test]
    fn to_client_should_drop_cookies_locations_and_hop_by_hop_headers() {
        let upstream = map(&[
            ("content-type", "text/event-stream"),
            ("content-length", "10"),
            ("set-cookie", "session=1"),
            ("location", "https://elsewhere.example"),
            ("connection", "close"),
            ("transfer-encoding", "chunked"),
            ("access-control-allow-origin", "*"),
            ("server", "x"),
            ("retry-after", "3"),
            ("x-should-retry", "true"),
            ("request-id", "req_1"),
            ("x-request-id", "r2"),
            ("anthropic-ratelimit-unified-status", "allowed"),
            ("openai-processing-ms", "5"),
            ("x-ratelimit-remaining-requests", "9"),
            ("content-encoding", "gzip"),
        ]);
        assert_eq!(
            names(&to_client(&upstream)),
            [
                "content-type",
                "content-length",
                "retry-after",
                "x-should-retry",
                "request-id",
                "x-request-id",
                "anthropic-ratelimit-unified-status",
                "openai-processing-ms",
                "x-ratelimit-remaining-requests",
                "content-encoding",
            ]
        );
    }
}
