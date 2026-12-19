use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::cell::{Cell, RefCell};
use std::future::ready;
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

// The DNS test certificate uses the workspace's existing synthetic TLS key.
use crate::test_certificates as certificates;

const ALPHA: &str = "alpha.fetch.test";
const BETA: &str = "beta.fetch.test";

struct Lab {
    address: SocketAddr,
    trust: ServerTrust,
    resolutions: RefCell<Vec<String>>,
    requests: Arc<Mutex<Vec<String>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Network for Lab {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, FetchAnswer> {
        self.resolutions.borrow_mut().push(host.to_owned());
        if ![ALPHA, BETA].contains(&host) || port != self.address.port() {
            return Err(FetchAnswer::Denied);
        }
        Ok(vec![self.address])
    }

    fn trust(&self) -> ServerTrust {
        self.trust.clone()
    }
}

impl Lab {
    async fn start(dns_certificate: bool) -> Self {
        use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
        let (ca, cert) = if dns_certificate {
            (
                include_bytes!("fixtures/ca.der").to_vec(),
                include_bytes!("fixtures/server.der").to_vec(),
            )
        } else {
            (
                STANDARD.decode(certificates::CA).unwrap(),
                STANDARD.decode(certificates::CERT).unwrap(),
            )
        };
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert)],
            PrivatePkcs8KeyDer::from(STANDARD.decode(certificates::KEY).unwrap()).into(),
        )
        .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&requests);
        let server = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let Ok(mut stream) = acceptor.accept(tcp).await else {
                    continue;
                };
                let mut input = Vec::new();
                let mut buf = [0; 512];
                while !input.windows(4).any(|w| w == b"\r\n\r\n") && input.len() < 8192 {
                    let Ok(n) = stream.read(&mut buf).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    input.extend_from_slice(&buf[..n]);
                }
                let headers = String::from_utf8(input).unwrap();
                let path = headers.split_whitespace().nth(1).unwrap_or("/").to_owned();
                observed.lock().unwrap().push(headers);
                if path == "/pending" {
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\na")
                        .await;
                    std::future::pending::<()>().await;
                }
                let _ = stream.write_all(&reply(&path, address.port())).await;
                let _ = stream.shutdown().await;
            }
        });
        Self {
            address,
            trust: ServerTrust::isolated(vec![ca.clone()], vec![ca], vec![]),
            resolutions: RefCell::default(),
            requests,
            server,
        }
    }

    async fn run<F, Fut>(&self, path: &str, hosts: &[&str], permit: F) -> FetchAnswer
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = bool>,
    {
        let url = format!("https://{ALPHA}:{}{path}", self.address.port());
        let hosts: Vec<_> = hosts.iter().map(|h| (*h).to_owned()).collect();
        fetch_with(
            self,
            &url,
            &hosts,
            Instant::now() + Duration::from_secs(120),
            permit,
        )
        .await
    }
}

fn reply(path: &str, port: u16) -> Vec<u8> {
    let reset = |location: &str| {
        format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nSet-Cookie: synthetic=fixture\r\nContent-Length: 0\r\n\r\n").into_bytes()
    };
    match path {
        "/cross" => reset(&format!("//{BETA}:{port}/relative#private-fragment")),
        "/relative" => reset("body"),
        "/loop" => reset("/loop"),
        "/foreign" => reset("https://foreign.fetch.test/"),
        "/downgrade" => reset(&format!("http://{ALPHA}:{port}/body")),
        "/user" => reset(&format!("https://fixture@{ALPHA}:{port}/body")),
        "/ambiguous" => reset("/body\r\nLocation: /body"),
        "/length" => format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        )
        .into_bytes(),
        "/boundary" | "/overflow" => {
            let n = MAX_BODY_BYTES + usize::from(path == "/overflow");
            let mut out = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n{:x}\r\n",
                n - 1
            )
            .into_bytes();
            out.extend(std::iter::repeat_n(b'x', n - 1));
            out.extend_from_slice(b"\r\n0\r\n\r\n");
            out
        }
        "/binary" => b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n\xff".to_vec(),
        "/encoded" => {
            b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 1\r\n\r\nx".to_vec()
        }
        "/body" => b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntext".to_vec(),
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
    }
}

#[tokio::test]
async fn pinned_tls_get_rechecks_every_hop_and_sends_no_ambient_headers() {
    let lab = Lab::start(true).await;
    let grants = RefCell::new(Vec::new());
    let answer = lab
        .run("/cross", &[ALPHA, BETA], |h| {
            grants.borrow_mut().push(h);
            ready(true)
        })
        .await;
    assert!(matches!(answer, FetchAnswer::Body{text} if text=="text"));
    assert_eq!(
        *grants.borrow(),
        [ALPHA, ALPHA, BETA, BETA, BETA, BETA, BETA]
    );
    assert_eq!(*lab.resolutions.borrow(), [ALPHA, BETA, BETA]);
    let requests = lab.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for (request, (path, host)) in
        requests
            .iter()
            .zip([("/cross", ALPHA), ("/relative", BETA), ("/body", BETA)])
    {
        let headers = request.to_ascii_lowercase();
        assert!(headers.starts_with(&format!("get {path} http/1.1\r\n")));
        assert!(headers.contains(&format!("\r\nhost: {host}:{}\r\n", lab.address.port())));
        assert!(headers.contains("\r\naccept-encoding: identity\r\n"));
        for header in [
            "authorization:",
            "proxy-authorization:",
            "referer:",
            "cookie:",
        ] {
            assert!(!headers.contains(header));
        }
    }
}

#[tokio::test]
async fn an_unlisted_host_or_revoked_invocation_cannot_send_or_release() {
    let lab = Lab::start(true).await;
    assert!(matches!(
        lab.run("/body", &[BETA], |_| ready(true)).await,
        FetchAnswer::Denied
    ));
    for (denied_call, resolutions, requests) in [(1, 0, 0), (2, 1, 0), (3, 1, 1)] {
        lab.resolutions.borrow_mut().clear();
        let calls = Cell::new(0);
        let answer = lab
            .run("/body", &[ALPHA], |_| {
                calls.set(calls.get() + 1);
                ready(calls.get() != denied_call)
            })
            .await;
        assert!(matches!(answer, FetchAnswer::Denied));
        assert_eq!(calls.get(), denied_call);
        assert_eq!(lab.resolutions.borrow().len(), resolutions);
        assert_eq!(lab.requests.lock().unwrap().len(), requests);
    }
}

#[tokio::test]
async fn redirects_require_a_fresh_reviewed_https_destination() {
    let lab = Lab::start(true).await;
    for path in ["/foreign", "/downgrade", "/user", "/cross", "/ambiguous"] {
        let before = lab.requests.lock().unwrap().len();
        let answer = lab.run(path, &[ALPHA], |_| ready(true)).await;
        if path == "/ambiguous" {
            assert!(matches!(answer, FetchAnswer::Unavailable));
        } else {
            assert!(matches!(answer, FetchAnswer::Denied));
        }
        assert_eq!(lab.requests.lock().unwrap().len(), before + 1);
        assert_eq!(lab.resolutions.borrow().len(), before + 1);
    }
    let before = lab.requests.lock().unwrap().len();
    assert!(matches!(
        lab.run("/loop", &[ALPHA], |_| ready(true)).await,
        FetchAnswer::Limit
    ));
    assert_eq!(
        lab.requests.lock().unwrap().len(),
        before + MAX_REDIRECTS + 1
    );
}

#[tokio::test]
async fn counts_real_chunked_bytes_and_accepts_only_complete_utf8() {
    let lab = Lab::start(true).await;
    let answer = lab.run("/boundary", &[ALPHA], |_| ready(true)).await;
    assert!(matches!(answer, FetchAnswer::Body{text} if text.len()==MAX_BODY_BYTES));
    for path in ["/length", "/overflow"] {
        assert!(matches!(
            lab.run(path, &[ALPHA], |_| ready(true)).await,
            FetchAnswer::Limit
        ));
    }
    for path in ["/binary", "/encoded", "/missing"] {
        assert!(matches!(
            lab.run(path, &[ALPHA], |_| ready(true)).await,
            FetchAnswer::Unavailable
        ));
    }
}

#[tokio::test]
async fn pinning_an_address_preserves_the_tls_hostname_check() {
    // Trusted CA and correct socket, but this certificate is only for an IP.
    let lab = Lab::start(false).await;
    assert!(matches!(
        lab.run("/body", &[ALPHA], |_| ready(true)).await,
        FetchAnswer::Unavailable
    ));
    assert_eq!(*lab.resolutions.borrow(), [ALPHA]);
    assert!(lab.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_production_verifier_honors_both_scopes_and_explicit_leaf_or_root_distrust() {
    let mut lab = Lab::start(true).await;
    let ca = include_bytes!("fixtures/ca.der").to_vec();
    let leaf = include_bytes!("fixtures/server.der").to_vec();
    for trust in [
        ServerTrust::isolated(vec![], vec![ca.clone()], vec![]),
        ServerTrust::isolated(vec![ca.clone()], vec![], vec![]),
        ServerTrust::isolated(vec![ca.clone()], vec![ca.clone()], vec![leaf]),
        ServerTrust::isolated(vec![ca.clone()], vec![ca.clone()], vec![ca.clone()]),
    ] {
        lab.trust = trust;
        assert!(matches!(
            lab.run("/body", &[ALPHA], |_| ready(true)).await,
            FetchAnswer::Unavailable
        ));
    }
    assert!(lab.requests.lock().unwrap().is_empty());
    lab.trust = ServerTrust::isolated(vec![ca.clone()], vec![ca], vec![]);
    assert!(
        matches!(lab.run("/body", &[ALPHA], |_| ready(true)).await, FetchAnswer::Body { text } if text == "text")
    );
}

#[tokio::test(start_paused = true)]
async fn deadline_cancels_a_pending_authorization_before_dns() {
    let lab = Lab::start(true).await;
    let answer = lab.run("/body", &[ALPHA], |_| std::future::pending()).await;
    assert!(matches!(answer, FetchAnswer::Unavailable));
    assert!(lab.resolutions.borrow().is_empty());
}

#[tokio::test]
async fn one_deadline_covers_the_partially_received_body() {
    let lab = Lab::start(true).await;
    let until_request = async {
        tokio::time::timeout(Duration::from_secs(30), async {
            while lab.requests.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("local listener did not receive a request");
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(121)).await;
    };
    let (answer, ()) = tokio::join!(
        lab.run("/pending", &[ALPHA], |_| ready(true)),
        until_request
    );
    assert!(matches!(answer, FetchAnswer::Unavailable));
    assert_eq!(lab.requests.lock().unwrap().len(), 1);
}

#[test]
fn all_dns_answers_must_be_public_and_belong_to_the_requested_port() {
    let public: SocketAddr = "8.8.8.8:443".parse().unwrap();
    for ip in [
        "0.0.0.0",
        "127.0.0.1",
        "10.1.2.3",
        "169.254.1.1",
        "172.16.0.1",
        "192.168.1.1",
        "100.64.0.1",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "198.18.0.1",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:127.0.0.1",
        "64:ff9b::1",
        "2001::1",
        "2001:db8::1",
        "2002::1",
        "3fff::1",
        "2606:4700::200:5efe:7f00:1",
        "fc00::1",
        "fe80::1",
        "ff02::1",
    ] {
        let address = SocketAddr::new(ip.parse().unwrap(), 443);
        assert!(
            matches!(
                approved_addresses([public, address], 443, public_address),
                Err(FetchAnswer::Denied)
            ),
            "{ip}"
        );
    }
    for socket in ["8.8.8.8:80", "[2606:4700:4700::1111%1]:443"] {
        assert!(matches!(
            approved_addresses([socket.parse().unwrap()], 443, public_address),
            Err(FetchAnswer::Denied)
        ));
    }
    let v6 = "[2606:4700:4700::1111]:443".parse().unwrap();
    assert!(
        matches!(approved_addresses([v6,public,v6],443,public_address),Ok(a) if a == [v6,public])
    );
    assert!(matches!(
        approved_addresses([], 443, public_address),
        Err(FetchAnswer::Unavailable)
    ));
    assert!(matches!(
        approved_addresses([public; MAX_ADDRESSES + 1], 443, public_address),
        Err(FetchAnswer::Limit)
    ));
}

#[tokio::test]
async fn production_path_rejects_literals_and_internal_names_before_resolution() {
    for host in [
        "127.0.0.1",
        "[::1]",
        "localhost",
        "service.localhost",
        "router.home.arpa",
        "machine.internal",
        "service.local",
        "local.",
        "service.local.",
    ] {
        let result = fetch(
            &format!("https://{host}/"),
            &[host.to_owned()],
            Instant::now() + Duration::from_secs(2),
            |_| async { panic!("grant must not be reached") },
        )
        .await;
        assert!(matches!(result, FetchAnswer::Denied), "{host}");
    }
}
