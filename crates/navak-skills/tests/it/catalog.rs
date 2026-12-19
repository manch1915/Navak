//! Catalog search against a fake HTTP server on 127.0.0.1; no real network.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use navak_skills::Error;
use navak_skills::catalog::{
    CatalogLimits, CatalogSource, SkillsShCatalog, is_repo, parse_search_response,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const ANSWER: &str = r#"{"query":"pdf","searchType":"fuzzy","skills":[
 {"id":"anthropics/skills/pdf","source":"anthropics/skills","skillId":"pdf","name":"pdf","installs":246169},
 {"id":"evil/x/y","source":"../../etc","skillId":"y","name":"y","installs":1},
 {"id":"o/r/z","source":"o/r","skillId":"../z","name":"z","installs":1},
 {"id":"o/r/hidden","source":"o/r","skillId":"hidden","name":"hid\u202eden\u0007","installs":-5},
 {"source":"o/r","skillId":"noid"}
]}"#;

/// Serves canned answers by query and records the request lines.
async fn server(seen: Arc<Mutex<Vec<String>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let line = head.lines().next().unwrap_or("").to_owned();
                seen.lock().unwrap().push(line.clone());
                let response: Vec<u8> = if line.contains("q=pdf") {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                        ANSWER.len()
                    )
                    .into_bytes()
                } else if line.contains("q=announced") {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5000000\r\nConnection: close\r\n\r\n{"
                        .to_vec()
                } else if line.contains("q=endless") {
                    let mut r = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
                    r.extend(std::iter::repeat_n(b' ', 3_000_000));
                    r
                } else if line.contains("q=garbage") {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot json!"
                        .to_vec()
                } else {
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                };
                let _ = sock.write_all(&response).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

fn catalog(base: &str) -> SkillsShCatalog {
    let limits = CatalogLimits {
        require_https: false,
        ..CatalogLimits::default()
    };
    SkillsShCatalog::with_client_builder(reqwest::Client::builder().no_proxy(), base, limits)
        .unwrap()
}

#[tokio::test]
async fn search_parses_and_cleans() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let base = server(seen.clone()).await;
    let results = catalog(&base).search("  pdf  ").await.unwrap();
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(results[0].source, "anthropics/skills");
    assert_eq!(results[0].skill_id, "pdf");
    assert_eq!(results[0].installs, 246_169);
    assert_eq!(results[1].name, "hidden");
    assert_eq!(results[1].installs, 0);
    let line = seen.lock().unwrap()[0].clone();
    assert!(line.starts_with("GET /api/search?q=pdf "), "{line}");
    assert!(catalog(&base).search("   ").await.unwrap().is_empty());
}

#[tokio::test]
async fn oversized_and_failed_answers() {
    let base = server(Arc::new(Mutex::new(Vec::new()))).await;
    let c = catalog(&base);
    assert!(matches!(c.search("announced").await, Err(Error::Limit(_))));
    assert!(matches!(c.search("endless").await, Err(Error::Limit(_))));
    assert!(matches!(c.search("garbage").await, Err(Error::Catalog(_))));
    assert!(matches!(c.search("other").await, Err(Error::Status(500))));
}

#[test]
fn addresses_are_checked() {
    let strict = CatalogLimits::default();
    assert!(SkillsShCatalog::new("https://skills.sh", strict).is_ok());
    assert!(matches!(
        SkillsShCatalog::new("http://skills.sh", strict),
        Err(Error::Catalog(_))
    ));
    assert!(matches!(
        SkillsShCatalog::new("file:///c:/x", strict),
        Err(Error::Catalog(_))
    ));
    assert!(matches!(
        SkillsShCatalog::new("https://user:pw@skills.sh", strict),
        Err(Error::Catalog(_))
    ));
    assert!(SkillsShCatalog::new("not a url", strict).is_err());
}

#[test]
fn response_shape_and_limits() {
    let many = format!(
        "{{\"skills\":[{}]}}",
        (0..300)
            .map(|i| format!("{{\"id\":\"o/r/s{i}\",\"source\":\"o/r\",\"skillId\":\"s{i}\",\"name\":\"s{i}\",\"installs\":{i}}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert_eq!(
        parse_search_response(many.as_bytes(), 100).unwrap().len(),
        100
    );
    assert!(parse_search_response(b"{}", 10).unwrap().is_empty());
    assert!(parse_search_response(b"[]", 10).is_err());
    assert!(is_repo("vercel-labs/skills"));
    for bad in ["", "a", "a/b/c", "../b", "a/..", "a b/c", "a/b?x"] {
        assert!(!is_repo(bad), "{bad}");
    }
}
