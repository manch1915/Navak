//! API address rules.
//!
//! A provider address receives the user's key, so it is checked strictly:
//!
//! - `https` always; `http` only to a loopback host (`localhost`, `127.0.0.0/8`, `::1`), or to
//!   a private network IP literal when the user turned on [`AddressPolicy::allow_insecure_http`].
//!   A host name other than `localhost` never gets plain `http`: what it resolves to is not
//!   known here and may change.
//! - No user name or password, no query and no fragment. These would either carry a secret
//!   into logs and settings files or change where the CLI sends requests.
//! - No unspecified, broadcast or multicast IP.
//! - No whitespace, control characters or `\` anywhere, and no `%` in the host: the URL
//!   standard would quietly rewrite them.
//!
//! The normalized form has no trailing `/`, so the CLI and this crate append paths the same way.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use reqwest::Url;

/// Longest accepted address, in bytes.
pub const MAX_URL_LEN: usize = 2048;

/// Options that relax the address rules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AddressPolicy {
    /// Allow plain `http` to a private network IP literal (`10/8`, `172.16/12`, `192.168/16`,
    /// `169.254/16`, `fc00::/7`, `fe80::/10`). The key then crosses the network unencrypted.
    pub allow_insecure_http: bool,
}

/// Why an address was refused. The address itself is never part of the message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AddressError {
    /// Empty after trimming.
    #[error("the address is empty")]
    Empty,
    /// Longer than [`MAX_URL_LEN`].
    #[error("the address is longer than {MAX_URL_LEN} bytes")]
    TooLong,
    /// Not a URL at all.
    #[error("the address is not a valid URL")]
    Invalid,
    /// Neither `https` nor `http`.
    #[error("only https addresses are accepted")]
    Scheme,
    /// Contains a user name or password.
    #[error("the address must not contain a user name or password")]
    UserInfo,
    /// Contains a query (`?…`).
    #[error("the address must not contain a query")]
    Query,
    /// Contains a fragment (`#…`).
    #[error("the address must not contain a fragment")]
    Fragment,
    /// Has no host.
    #[error("the address has no host")]
    NoHost,
    /// An unspecified, broadcast or multicast IP.
    #[error("the address points to an IP that cannot be a server")]
    BadIp,
    /// Plain `http` to a host that is neither loopback nor an allowed private IP.
    #[error("plain http is only accepted for this computer; use https")]
    InsecureHttp,
    /// Plain `http` to a private network IP without the insecure flag.
    #[error("plain http on the local network needs the insecure http option")]
    InsecureHttpNeedsFlag,
    /// The model list address has another origin than the API address.
    #[error("the model list address must use the same host and port as the API address")]
    OtherOrigin,
}

/// A checked and normalized API address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ApiUrl {
    /// Normalized text, without a trailing `/`.
    text: String,
    origin: Origin,
    loopback: bool,
}

/// `scheme://host:port` of an address, always with an explicit port.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin(String);

impl Origin {
    /// The origin as text, e.g. `https://api.example.com:443`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The origin of a URL about to be requested, built the same way as an [`ApiUrl`]'s, so
    /// the two compare equal exactly when the request goes where the key belongs.
    pub(crate) fn of(url: &Url) -> Option<Self> {
        let host = url.host_str().filter(|h| !h.is_empty())?;
        let port = url.port_or_known_default()?;
        Some(Self(format!("{}://{host}:{port}", url.scheme())))
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for ApiUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl ApiUrl {
    /// Checks and normalizes `input` under `policy`.
    ///
    /// # Errors
    ///
    /// An [`AddressError`] naming the first rule the address breaks.
    pub fn parse(input: &str, policy: AddressPolicy) -> Result<Self, AddressError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(AddressError::Empty);
        }
        if input.len() > MAX_URL_LEN {
            return Err(AddressError::TooLong);
        }
        // The URL standard silently drops tabs and line breaks, reads `\` as `/` and decodes
        // `%` in the host. Each of these makes the stored text differ from what the user saw,
        // so they are refused instead of normalized.
        if input
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        {
            return Err(AddressError::Invalid);
        }
        let authority = input
            .split_once("://")
            .map_or(input, |(_, rest)| rest)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if authority.contains('%') {
            return Err(AddressError::Invalid);
        }
        let url = Url::parse(input).map_err(|_| AddressError::Invalid)?;
        let secure = match url.scheme() {
            "https" => true,
            "http" => false,
            _ => return Err(AddressError::Scheme),
        };
        if !url.username().is_empty() || url.password().is_some() {
            return Err(AddressError::UserInfo);
        }
        if url.query().is_some() {
            return Err(AddressError::Query);
        }
        if url.fragment().is_some() {
            return Err(AddressError::Fragment);
        }
        let host = url
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or(AddressError::NoHost)?;
        let kind = classify_host(host)?;
        if !secure {
            match kind {
                HostKind::Loopback => {}
                HostKind::Private if policy.allow_insecure_http => {}
                HostKind::Private => return Err(AddressError::InsecureHttpNeedsFlag),
                HostKind::Public | HostKind::Name => return Err(AddressError::InsecureHttp),
            }
        }
        let origin = Origin::of(&url).ok_or(AddressError::Invalid)?;
        let mut text = url.as_str().to_owned();
        while text.ends_with('/') {
            text.pop();
        }
        Ok(Self {
            text,
            origin,
            loopback: kind == HostKind::Loopback,
        })
    }

    /// Whether the host is this computer (`localhost`, `127.0.0.0/8`, `::1`).
    pub fn is_loopback(&self) -> bool {
        self.loopback
    }

    /// The normalized address, without a trailing `/`.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The origin a key for this address is bound to.
    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// Whether the address uses `https`.
    pub fn is_https(&self) -> bool {
        self.text.starts_with("https://")
    }

    /// This address with `path` (which starts with `/`) appended.
    pub(crate) fn join(&self, path: &str) -> Result<Url, AddressError> {
        Url::parse(&format!("{}{path}", self.text)).map_err(|_| AddressError::Invalid)
    }

    /// The address as a URL to request.
    pub(crate) fn url(&self) -> Result<Url, AddressError> {
        Url::parse(&self.text).map_err(|_| AddressError::Invalid)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostKind {
    Loopback,
    Private,
    Public,
    Name,
}

fn classify_host(host: &str) -> Result<HostKind, AddressError> {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    match bare.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => classify_v4(ip),
        Ok(IpAddr::V6(ip)) => match ip.to_ipv4_mapped() {
            Some(v4) => classify_v4(v4),
            None => classify_v6(ip),
        },
        Err(_) if host.eq_ignore_ascii_case("localhost") => Ok(HostKind::Loopback),
        Err(_) => Ok(HostKind::Name),
    }
}

fn classify_v4(ip: Ipv4Addr) -> Result<HostKind, AddressError> {
    if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        Err(AddressError::BadIp)
    } else if ip.is_loopback() {
        Ok(HostKind::Loopback)
    } else if ip.is_private() || ip.is_link_local() {
        Ok(HostKind::Private)
    } else {
        Ok(HostKind::Public)
    }
}

fn classify_v6(ip: Ipv6Addr) -> Result<HostKind, AddressError> {
    let first = ip.segments()[0];
    if ip.is_unspecified() || ip.is_multicast() {
        Err(AddressError::BadIp)
    } else if ip.is_loopback() {
        Ok(HostKind::Loopback)
    } else if (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80 {
        Ok(HostKind::Private)
    } else {
        Ok(HostKind::Public)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRICT: AddressPolicy = AddressPolicy {
        allow_insecure_http: false,
    };
    const LAX: AddressPolicy = AddressPolicy {
        allow_insecure_http: true,
    };

    #[test]
    fn parse_should_follow_the_address_table() {
        use AddressError as E;
        // (input, strict result, result with the insecure flag); Ok carries (text, origin).
        type Row = (
            &'static str,
            Result<(&'static str, &'static str), AddressError>,
            Result<(&'static str, &'static str), AddressError>,
        );
        let rows: &[Row] = &[
            (
                "https://api.example.com",
                Ok(("https://api.example.com", "https://api.example.com:443")),
                Ok(("https://api.example.com", "https://api.example.com:443")),
            ),
            (
                "  HTTPS://API.Example.com/anthropic/  ",
                Ok((
                    "https://api.example.com/anthropic",
                    "https://api.example.com:443",
                )),
                Ok((
                    "https://api.example.com/anthropic",
                    "https://api.example.com:443",
                )),
            ),
            (
                "https://api.example.com:8443/v1",
                Ok((
                    "https://api.example.com:8443/v1",
                    "https://api.example.com:8443",
                )),
                Ok((
                    "https://api.example.com:8443/v1",
                    "https://api.example.com:8443",
                )),
            ),
            (
                "http://localhost:11434/v1",
                Ok(("http://localhost:11434/v1", "http://localhost:11434")),
                Ok(("http://localhost:11434/v1", "http://localhost:11434")),
            ),
            (
                "http://127.0.0.1",
                Ok(("http://127.0.0.1", "http://127.0.0.1:80")),
                Ok(("http://127.0.0.1", "http://127.0.0.1:80")),
            ),
            (
                "http://127.1.2.3:9",
                Ok(("http://127.1.2.3:9", "http://127.1.2.3:9")),
                Ok(("http://127.1.2.3:9", "http://127.1.2.3:9")),
            ),
            (
                "http://[::1]:8080/",
                Ok(("http://[::1]:8080", "http://[::1]:8080")),
                Ok(("http://[::1]:8080", "http://[::1]:8080")),
            ),
            (
                "http://[::ffff:127.0.0.1]:8080",
                Ok(("http://[::ffff:7f00:1]:8080", "http://[::ffff:7f00:1]:8080")),
                Ok(("http://[::ffff:7f00:1]:8080", "http://[::ffff:7f00:1]:8080")),
            ),
            (
                "http://192.168.1.20:8000/v1",
                Err(E::InsecureHttpNeedsFlag),
                Ok(("http://192.168.1.20:8000/v1", "http://192.168.1.20:8000")),
            ),
            (
                "http://10.23.42.17",
                Err(E::InsecureHttpNeedsFlag),
                Ok(("http://10.23.42.17", "http://10.23.42.17:80")),
            ),
            (
                "http://172.16.0.1",
                Err(E::InsecureHttpNeedsFlag),
                Ok(("http://172.16.0.1", "http://172.16.0.1:80")),
            ),
            (
                "http://[fd00::1]",
                Err(E::InsecureHttpNeedsFlag),
                Ok(("http://[fd00::1]", "http://[fd00::1]:80")),
            ),
            (
                "http://172.32.0.1",
                Err(E::InsecureHttp),
                Err(E::InsecureHttp),
            ),
            ("http://8.8.8.8", Err(E::InsecureHttp), Err(E::InsecureHttp)),
            (
                "http://api.example.com",
                Err(E::InsecureHttp),
                Err(E::InsecureHttp),
            ),
            (
                "http://localhost.example.com",
                Err(E::InsecureHttp),
                Err(E::InsecureHttp),
            ),
            (
                "http://mybox.lan:8000",
                Err(E::InsecureHttp),
                Err(E::InsecureHttp),
            ),
            (
                "https://user:pw@api.example.com",
                Err(E::UserInfo),
                Err(E::UserInfo),
            ),
            (
                "https://user@api.example.com",
                Err(E::UserInfo),
                Err(E::UserInfo),
            ),
            (
                "https://:pw@api.example.com",
                Err(E::UserInfo),
                Err(E::UserInfo),
            ),
            (
                "https://api.example.com/v1?key=abc",
                Err(E::Query),
                Err(E::Query),
            ),
            ("https://api.example.com/?", Err(E::Query), Err(E::Query)),
            (
                "https://api.example.com/v1#x",
                Err(E::Fragment),
                Err(E::Fragment),
            ),
            (
                "https://api.example.com#",
                Err(E::Fragment),
                Err(E::Fragment),
            ),
            ("ftp://api.example.com", Err(E::Scheme), Err(E::Scheme)),
            ("file:///C:/x", Err(E::Scheme), Err(E::Scheme)),
            ("ws://localhost", Err(E::Scheme), Err(E::Scheme)),
            ("api.example.com", Err(E::Invalid), Err(E::Invalid)),
            ("https://", Err(E::Invalid), Err(E::Invalid)),
            ("", Err(E::Empty), Err(E::Empty)),
            ("   ", Err(E::Empty), Err(E::Empty)),
            ("https://0.0.0.0", Err(E::BadIp), Err(E::BadIp)),
            ("http://0.0.0.0", Err(E::BadIp), Err(E::BadIp)),
            ("https://[::]", Err(E::BadIp), Err(E::BadIp)),
            ("https://255.255.255.255", Err(E::BadIp), Err(E::BadIp)),
            ("https://224.0.0.1", Err(E::BadIp), Err(E::BadIp)),
            // Numeric IPv4 forms are normalized first and judged by the address they mean.
            (
                "http://2130706433:8080",
                Ok(("http://127.0.0.1:8080", "http://127.0.0.1:8080")),
                Ok(("http://127.0.0.1:8080", "http://127.0.0.1:8080")),
            ),
            (
                "http://0177.0.0.1",
                Ok(("http://127.0.0.1", "http://127.0.0.1:80")),
                Ok(("http://127.0.0.1", "http://127.0.0.1:80")),
            ),
            (
                "http://0x7f.0.0.1",
                Ok(("http://127.0.0.1", "http://127.0.0.1:80")),
                Ok(("http://127.0.0.1", "http://127.0.0.1:80")),
            ),
            (
                "http://3232235777",
                Err(E::InsecureHttpNeedsFlag),
                Ok(("http://192.168.1.1", "http://192.168.1.1:80")),
            ),
            (
                "http://0x08080808",
                Err(E::InsecureHttp),
                Err(E::InsecureHttp),
            ),
            // Names that only look local are names.
            (
                "http://localhost.",
                Err(E::InsecureHttp),
                Err(E::InsecureHttp),
            ),
            (
                "http://foo.localhost",
                Err(E::InsecureHttp),
                Err(E::InsecureHttp),
            ),
            (
                "https://localhost.",
                Ok(("https://localhost.", "https://localhost.:443")),
                Ok(("https://localhost.", "https://localhost.:443")),
            ),
            // International names become punycode.
            (
                "https://пример.рф/v1",
                Ok((
                    "https://xn--e1afmkfd.xn--p1ai/v1",
                    "https://xn--e1afmkfd.xn--p1ai:443",
                )),
                Ok((
                    "https://xn--e1afmkfd.xn--p1ai/v1",
                    "https://xn--e1afmkfd.xn--p1ai:443",
                )),
            ),
            (
                "http://пример.рф",
                Err(E::InsecureHttp),
                Err(E::InsecureHttp),
            ),
            // Rewrites the URL standard would do quietly are refused.
            (
                "https://api%2Eexample.com",
                Err(E::Invalid),
                Err(E::Invalid),
            ),
            ("http://%31%32%37.0.0.1", Err(E::Invalid), Err(E::Invalid)),
            (
                "https://api.exa\tmple.com",
                Err(E::Invalid),
                Err(E::Invalid),
            ),
            (
                "https://api.example.com/v\n1",
                Err(E::Invalid),
                Err(E::Invalid),
            ),
            (
                "https://api.example.com/a b",
                Err(E::Invalid),
                Err(E::Invalid),
            ),
            (
                "https:\\\\api.example.com\\v1",
                Err(E::Invalid),
                Err(E::Invalid),
            ),
            (
                "https://api.example.com\\@evil.example.com",
                Err(E::Invalid),
                Err(E::Invalid),
            ),
            // IPv6 corners.
            (
                "http://[::127.0.0.1]",
                Err(E::InsecureHttp),
                Err(E::InsecureHttp),
            ),
            (
                "https://[::127.0.0.1]",
                Ok(("https://[::7f00:1]", "https://[::7f00:1]:443")),
                Ok(("https://[::7f00:1]", "https://[::7f00:1]:443")),
            ),
            ("http://[fe80::1%25eth0]", Err(E::Invalid), Err(E::Invalid)),
            (
                "http://[fe80::1]",
                Err(E::InsecureHttpNeedsFlag),
                Ok(("http://[fe80::1]", "http://[fe80::1]:80")),
            ),
        ];
        for (input, strict, lax) in rows {
            for (policy, expected) in [(STRICT, strict), (LAX, lax)] {
                let got = ApiUrl::parse(input, policy)
                    .map(|u| (u.as_str().to_owned(), u.origin().as_str().to_owned()));
                let want = expected.clone().map(|(t, o)| (t.to_owned(), o.to_owned()));
                assert_eq!(got, want, "input {input:?}, policy {policy:?}");
            }
        }
    }

    #[test]
    fn parse_should_refuse_an_overlong_address() {
        let long = format!("https://api.example.com/{}", "a".repeat(MAX_URL_LEN));
        assert_eq!(ApiUrl::parse(&long, STRICT), Err(AddressError::TooLong));
    }

    #[test]
    fn origin_should_differ_by_scheme_host_and_port() {
        let a = ApiUrl::parse("https://api.example.com/a", STRICT).unwrap();
        let b = ApiUrl::parse("https://api.example.com:443/b", STRICT).unwrap();
        let c = ApiUrl::parse("https://api.example.com:444/a", STRICT).unwrap();
        let d = ApiUrl::parse("https://evil.example.com/a", STRICT).unwrap();
        let e = ApiUrl::parse("http://localhost:443", STRICT).unwrap();
        assert_eq!(a.origin(), b.origin());
        assert_ne!(a.origin(), c.origin());
        assert_ne!(a.origin(), d.origin());
        assert_ne!(e.origin().as_str(), "https://localhost:443");
        assert!(a.is_https());
        assert!(!e.is_https());
    }

    #[test]
    fn join_should_append_a_path_without_a_double_slash() {
        let a = ApiUrl::parse("https://api.example.com/anthropic/", STRICT).unwrap();
        assert_eq!(
            a.join("/v1/messages").unwrap().as_str(),
            "https://api.example.com/anthropic/v1/messages"
        );
        let root = ApiUrl::parse("https://api.example.com", STRICT).unwrap();
        assert_eq!(
            root.join("/v1/models").unwrap().as_str(),
            "https://api.example.com/v1/models"
        );
    }
}
