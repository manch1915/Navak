//! Which requests the relay serves, per wire API.
//!
//! The list is closed: anything not named here is answered `404` by the relay itself and
//! never reaches the provider. Paths are matched exactly, so `/v1/messages/` or an encoded
//! variant of a path is refused too.

use http::Method;

use crate::Compat;

/// A request the relay knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// Anthropic `POST /v1/messages`.
    Messages,
    /// Anthropic `POST /v1/messages/count_tokens`.
    CountTokens,
    /// Anthropic `HEAD /api/hello`, the CLI's connection warm-up; answered locally.
    Hello,
    /// OpenAI `POST /v1/responses`.
    Responses,
    /// OpenAI `GET /v1/models`.
    Models,
}

impl Route {
    /// The route of `method` and `path` over every wire API, or `None`.
    pub(crate) fn of(method: &Method, path: &str) -> Option<Self> {
        match (method.as_str(), path) {
            ("POST", "/v1/messages") => Some(Self::Messages),
            ("POST", "/v1/messages/count_tokens") => Some(Self::CountTokens),
            ("HEAD", "/api/hello") => Some(Self::Hello),
            ("POST", "/v1/responses") => Some(Self::Responses),
            ("GET", "/v1/models") => Some(Self::Models),
            _ => None,
        }
    }

    /// Whether a lease for `compat` may use this route. Model discovery is off for Claude
    /// Code, so Anthropic leases get no model list.
    pub(crate) fn serves(self, compat: Compat) -> bool {
        match compat {
            Compat::Anthropic => matches!(self, Self::Messages | Self::CountTokens | Self::Hello),
            Compat::OpenAiResponses => matches!(self, Self::Responses | Self::Models),
        }
    }

    /// What is appended to the provider's address, or `None` for a route answered locally.
    ///
    /// Anthropic paths are kept as the CLI sends them, as it would append them to the
    /// provider's address itself. An OpenAI client is given `…/v1` as its base, so `/v1` is
    /// taken off again.
    pub(crate) fn upstream_path(self) -> Option<&'static str> {
        match self {
            Self::Messages => Some("/v1/messages"),
            Self::CountTokens => Some("/v1/messages/count_tokens"),
            Self::Responses => Some("/responses"),
            Self::Models => Some("/models"),
            Self::Hello => None,
        }
    }

    /// The path as the client sent it, without a query: safe to write to the log.
    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::Messages => "/v1/messages",
            Self::CountTokens => "/v1/messages/count_tokens",
            Self::Hello => "/api/hello",
            Self::Responses => "/v1/responses",
            Self::Models => "/v1/models",
        }
    }
}

/// The only query accepted is the CLI's `beta=true`; anything else could carry data the
/// relay would forward without looking at it.
pub(crate) fn query_allowed(query: Option<&str>) -> bool {
    matches!(query, None | Some("beta=true"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_of_should_match_exact_methods_and_paths_only() {
        assert_eq!(
            Route::of(&Method::POST, "/v1/messages"),
            Some(Route::Messages)
        );
        assert_eq!(
            Route::of(&Method::POST, "/v1/messages/count_tokens"),
            Some(Route::CountTokens)
        );
        assert_eq!(Route::of(&Method::HEAD, "/api/hello"), Some(Route::Hello));
        assert_eq!(
            Route::of(&Method::POST, "/v1/responses"),
            Some(Route::Responses)
        );
        assert_eq!(Route::of(&Method::GET, "/v1/models"), Some(Route::Models));
        for (method, path) in [
            (Method::GET, "/v1/messages"),
            (Method::OPTIONS, "/v1/messages"),
            (Method::PUT, "/v1/messages"),
            (Method::POST, "/v1/messages/"),
            (Method::POST, "//v1/messages"),
            (Method::POST, "/v1/%6Dessages"),
            (Method::POST, "/V1/messages"),
            (Method::POST, "/v1/complete"),
            (Method::GET, "/"),
            (Method::GET, "/api/hello"),
            (Method::POST, "/responses"),
        ] {
            assert_eq!(Route::of(&method, path), None, "{method} {path}");
        }
    }

    #[test]
    fn serves_should_split_routes_by_wire_api() {
        for route in [Route::Messages, Route::CountTokens, Route::Hello] {
            assert!(route.serves(Compat::Anthropic));
            assert!(!route.serves(Compat::OpenAiResponses));
        }
        for route in [Route::Responses, Route::Models] {
            assert!(!route.serves(Compat::Anthropic));
            assert!(route.serves(Compat::OpenAiResponses));
        }
    }

    #[test]
    fn query_allowed_should_accept_only_beta_true() {
        assert!(query_allowed(None));
        assert!(query_allowed(Some("beta=true")));
        for query in [
            "",
            "foo=1",
            "beta=true&x=1",
            "beta=false",
            "BETA=true",
            "beta=true&",
        ] {
            assert!(!query_allowed(Some(query)), "{query}");
        }
    }
}
