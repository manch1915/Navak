//! HTTPS responses for an installed component with reviewed host permissions.
use serde::{Deserialize, Serialize};
use url::Url;

/// Largest URL carried on the private pipe.
pub const MAX_URL_BYTES: usize = 8 * 1024;
/// Largest decoded response delivered to a guest.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// JSON string escapes can use six bytes for a single source byte.
pub const FETCH_FRAME_BYTES: usize = 6 * MAX_BODY_BYTES + 256;

/// Result read by the trusted host. A body needs a final release from the engine.
#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum FetchAnswer {
    /// Complete bounded UTF-8 body.
    Body {
        /// Remote content supplied to the guest as a string.
        text: String,
    },
    /// The current grant does not cover this operation.
    Denied,
    /// An input or response limit was reached.
    Limit,
    /// The request or its final authorization could not be completed.
    Unavailable,
}

/// Checks a URL against the exact DNS names in a signed manifest or a current grant.
/// The returned address is suitable for a GET and carries no fragment or credentials.
pub fn permitted_url(raw: &str, hosts: &[String]) -> Option<Url> {
    if raw.len() > MAX_URL_BYTES
        || raw.trim() != raw
        || raw.contains('\\')
        || raw.bytes().any(|byte| byte.is_ascii_control())
    {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if !scheme.eq_ignore_ascii_case("https") || authority.is_empty() || authority.contains('@') {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if !url.username().is_empty() || url.password().is_some() || !hosts.iter().any(|h| h == host) {
        return None;
    }
    url.set_fragment(None);
    (url.as_str().len() <= MAX_URL_BYTES).then_some(url)
}

/// Engine callback bound to an installed, signed component.
pub trait HttpFetcher: std::fmt::Debug + Send + Sync {
    /// Fetch a bounded text response after rechecking the active installation and destination.
    fn fetch(&self, url: &str) -> FetchAnswer;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_reviewed_https_host_reaches_the_fetcher() {
        let hosts = vec!["api.example.test".to_owned()];
        let url = permitted_url("HTTPS://API.EXAMPLE.TEST/path?item=1#section", &hosts).unwrap();
        assert_eq!(url.as_str(), "https://api.example.test/path?item=1");
        for address in [
            "http://api.example.test/path",
            "https://other.example.test/",
            "https://sub.api.example.test/",
            "https://user@api.example.test/",
            "https://@api.example.test/",
            "https://api.example.test/\nnext",
        ] {
            assert!(permitted_url(address, &hosts).is_none());
        }
        assert!(permitted_url(url.as_str(), &[]).is_none());
        assert!(
            permitted_url(
                &format!("https://api.example.test/{}", "x".repeat(MAX_URL_BYTES)),
                &hosts
            )
            .is_none()
        );
    }

    #[test]
    fn the_entire_escaped_body_fits_the_private_frame() {
        let answer = FetchAnswer::Body {
            text: "\0".repeat(MAX_BODY_BYTES),
        };
        let encoded = serde_json::to_vec(&answer).unwrap();
        assert!(encoded.len() >= 6 * MAX_BODY_BYTES && encoded.len() <= FETCH_FRAME_BYTES);
        let FetchAnswer::Body { text } = serde_json::from_slice(&encoded).unwrap() else {
            panic!("missing body")
        };
        assert_eq!(text.len(), MAX_BODY_BYTES);
    }
}
