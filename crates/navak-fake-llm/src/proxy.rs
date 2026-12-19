//! A recording HTTP proxy: writes down every host a client asks for.
//!
//! `CONNECT host:port` (what `HTTPS_PROXY` clients send) is tunnelled only to a
//! loopback address and only when [`ProxyOptions::tunnel_loopback`] is on; every other
//! target gets `403`, so nothing leaves the machine. A plain proxied request
//! (`GET http://host/...`, what `HTTP_PROXY` clients send) is recorded and refused.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::body::{Body, full};

/// How a [`RecordingProxy`] treats requests.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProxyOptions {
    /// Tunnel `CONNECT` requests to loopback addresses (`127.0.0.1`, `localhost`,
    /// `[::1]`). Everything else is always refused.
    pub tunnel_loopback: bool,
}

/// One request the proxy received.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProxyRecord {
    /// `CONNECT`, `GET`, ...
    pub method: String,
    /// `host:port` the client wanted.
    pub target: String,
    /// Whether the proxy let it through.
    pub allowed: bool,
}

/// A running recording proxy on `127.0.0.1`. Stops when dropped.
#[derive(Debug)]
pub struct RecordingProxy {
    addr: SocketAddr,
    log: Arc<Mutex<Vec<ProxyRecord>>>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl RecordingProxy {
    /// Starts the proxy on a free port of `127.0.0.1`.
    ///
    /// # Errors
    /// When the port cannot be bound.
    pub async fn start(options: ProxyOptions) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let log = Arc::new(Mutex::new(Vec::new()));
        let (stop, mut stopped) = oneshot::channel::<()>();
        let shared = Arc::clone(&log);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { continue };
                        let log = Arc::clone(&shared);
                        tokio::spawn(async move {
                            let service = service_fn(move |request| {
                                let log = Arc::clone(&log);
                                async move { Ok::<_, Infallible>(handle(options, &log, request)) }
                            });
                            let _ = http1::Builder::new()
                                .serve_connection(TokioIo::new(stream), service)
                                .with_upgrades()
                                .await;
                        });
                    }
                }
            }
        });
        Ok(Self {
            addr,
            log,
            stop: Some(stop),
            task,
        })
    }

    /// `http://127.0.0.1:<port>`, the value for `HTTPS_PROXY` and `HTTP_PROXY`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Every request so far, oldest first.
    pub fn requests(&self) -> Vec<ProxyRecord> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for RecordingProxy {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

/// Whether `target` (`host:port`) names this machine.
fn is_loopback(target: &str) -> bool {
    let host = match target.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => target,
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn status(code: StatusCode) -> Response<Body> {
    let mut response = Response::new(full(Bytes::new()));
    *response.status_mut() = code;
    response
}

fn handle(
    options: ProxyOptions,
    log: &Mutex<Vec<ProxyRecord>>,
    request: Request<Incoming>,
) -> Response<Body> {
    let method = request.method().clone();
    let target = request
        .uri()
        .authority()
        .map(|authority| {
            let port = authority.port_u16().unwrap_or_else(|| {
                if request.uri().scheme_str() == Some("https") {
                    443
                } else {
                    80
                }
            });
            format!("{}:{port}", authority.host())
        })
        .or_else(|| {
            request
                .headers()
                .get(http::header::HOST)
                .and_then(|host| host.to_str().ok())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let allowed = method == Method::CONNECT && options.tunnel_loopback && is_loopback(&target);
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(ProxyRecord {
            method: method.to_string(),
            target: target.clone(),
            allowed,
        });
    if !allowed {
        return status(StatusCode::FORBIDDEN);
    }
    tokio::spawn(async move {
        let Ok(upgraded) = hyper::upgrade::on(request).await else {
            return;
        };
        let Ok(mut server) = TcpStream::connect(&target).await else {
            return;
        };
        let mut client = TokioIo::new(upgraded);
        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
    });
    status(StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::is_loopback;

    #[test]
    fn loopback_targets_are_recognized() {
        assert!(is_loopback("127.0.0.1:443"));
        assert!(is_loopback("localhost:80"));
        assert!(is_loopback("[::1]:8080"));
        assert!(!is_loopback("api.anthropic.com:443"));
        assert!(!is_loopback("127.0.0.1.example.com:443"));
    }
}
