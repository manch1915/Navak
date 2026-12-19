use super::{ACCEPTED, HOST, WITHHELD};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;

pub(super) struct Endpoint {
    pub(super) address: SocketAddr,
    pub(super) requests: Arc<AtomicUsize>,
    server: JoinHandle<()>,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Endpoint {
    pub(super) async fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let key = PrivatePkcs8KeyDer::from(STANDARD.decode(crate::test_certificates::KEY).unwrap());
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(
                include_bytes!("../http_transport/fixtures/server.der").to_vec(),
            )],
            key.into(),
        )
        .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&requests);
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let Ok(mut tls) = acceptor.accept(socket).await else {
                    continue;
                };
                let mut input = Vec::new();
                let mut buffer = [0; 512];
                while input.len() < 8192 && !input.windows(4).any(|v| v == b"\r\n\r\n") {
                    let n = tls.read(&mut buffer).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    input.extend_from_slice(&buffer[..n]);
                }
                let request = String::from_utf8(input).unwrap().to_ascii_lowercase();
                assert!(request.starts_with("get /value http/1.1\r\n"));
                assert!(request.contains(&format!("\r\nhost: {HOST}:{}\r\n", address.port())));
                let body = if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    ACCEPTED
                } else {
                    WITHHELD
                };
                tls.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
                let _ = tls.shutdown().await;
            }
        });
        Self {
            address,
            requests,
            server,
        }
    }
}
