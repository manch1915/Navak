//! Receive only the browser response on the one native loopback listener.

use std::convert::Infallible;
use std::sync::Mutex;
use std::time::Duration;

use http_body_util::Full;
use hyper::body::Bytes;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Response, StatusCode};
use hyper_util::rt::TokioIo;
use navak_ipc::ConnectorPhase as Phase;
use navak_mcp::oauth::authorization::{
    AuthorizationError, CallbackListener, CodeGrant, PendingAuthorization,
};
use tokio::time::{Instant, timeout, timeout_at};

pub(super) async fn receive(
    listener: CallbackListener,
    pending: &mut PendingAuthorization,
) -> Result<CodeGrant, Phase> {
    let expiry = Instant::from_std(pending.expires_at());
    timeout_at(expiry, async {
        loop {
            let (stream, addr) = listener
                .socket()
                .accept()
                .await
                .map_err(|_| Phase::Failed)?;
            if !addr.ip().is_loopback() {
                continue;
            }
            let state = Mutex::new((&mut *pending, None));
            let respond = service_fn(|request| {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let (code, message) = match guard.0.callback(&request) {
                    Ok(grant) => {
                        guard.1 = Some(Ok(grant));
                        (StatusCode::OK, "Authorization received. Return to Navak.")
                    }
                    Err(AuthorizationError::Denied) => {
                        guard.1 = Some(Err(Phase::Denied));
                        (StatusCode::OK, "Authorization declined. Return to Navak.")
                    }
                    Err(_) => (StatusCode::BAD_REQUEST, "Invalid authorization response."),
                };
                let mut response = Response::new(Full::new(Bytes::from_static(message.as_bytes())));
                *response.status_mut() = code;
                response.headers_mut().insert(
                    hyper::header::CACHE_CONTROL,
                    hyper::header::HeaderValue::from_static("no-store"),
                );
                response.headers_mut().insert(
                    hyper::header::REFERRER_POLICY,
                    hyper::header::HeaderValue::from_static("no-referrer"),
                );
                async move { Ok::<_, Infallible>(response) }
            });
            let _ = timeout(
                Duration::from_secs(3),
                http1::Builder::new()
                    .keep_alive(false)
                    .max_buf_size(16 * 1024)
                    .max_headers(32)
                    .serve_connection(TokioIo::new(stream), respond),
            )
            .await;
            if let Some(result) = state
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .1
            {
                return result;
            }
        }
    })
    .await
    .unwrap_or(Err(Phase::Expired))
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::mcp::{ServerName, ServerSpec, Transport};
    use navak_mcp::oauth::{ConnectorMetadata, token::RegisteredClient};
    use reqwest::Url;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[tokio::test]
    async fn browser_acceptance_and_denial_reach_the_native_owner_flow() {
        let resource = "https://mcp.example.test/mcp";
        let issuer = "https://issuer.example.test";
        let metadata = ConnectorMetadata {
            resource: resource.into(),
            issuer: issuer.into(),
            authorization_response_iss_parameter_supported: false,
            authorization_endpoint: Url::parse("https://issuer.example.test/authorize").unwrap(),
            token_endpoint: Url::parse("https://issuer.example.test/token").unwrap(),
            registration_endpoint: None,
        };
        let selected = ServerSpec::new(
            ServerName::new("fixture").unwrap(),
            Transport::Http {
                url: resource.into(),
                headers: Default::default(),
                secret_headers: Vec::new(),
            },
        );
        let client = RegisteredClient::provisioned(
            &selected,
            &metadata,
            &metadata.token_endpoint,
            "fixture",
        )
        .unwrap();
        for denied in [false, true] {
            let listener = CallbackListener::bind().await.unwrap();
            let redirect = listener.redirect_uri(&metadata).unwrap();
            let address = listener.socket().local_addr().unwrap();
            let (url, mut pending) = PendingAuthorization::begin(
                &metadata,
                &metadata.authorization_endpoint,
                &selected,
                &client,
                &listener,
            )
            .unwrap();
            let url = Url::parse(url.expose_str().unwrap()).unwrap();
            let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1;
            let params = if denied {
                "error=access_denied"
            } else {
                "code=fixture-code"
            };
            let browser = async {
                for (query, status) in [
                    ("state=incorrect&code=foreign".to_owned(), "400"),
                    (format!("state={state}&{params}"), "200"),
                ] {
                    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
                    let request = format!(
                        "GET {}?{} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                        redirect.path(),
                        query,
                        redirect.authority()
                    );
                    stream.write_all(request.as_bytes()).await.unwrap();
                    let mut reply = String::new();
                    stream.read_to_string(&mut reply).await.unwrap();
                    assert!(reply.starts_with(&format!("HTTP/1.1 {status}")));
                    assert!(!reply.contains(state.as_ref()) && !reply.contains("fixture-code"));
                }
            };
            let (result, ()) = tokio::join!(receive(listener, &mut pending), browser);
            if denied {
                assert!(matches!(result, Err(Phase::Denied)));
            } else {
                assert!(result.is_ok());
            }
        }
    }
}
