//! Connection check and model list against small fake HTTP servers on loopback.

#![allow(clippy::unwrap_used, reason = "test helpers")]

use crate::common;

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{ANTHROPIC_OK, Fake, Mode, RESPONSES_OK, Reply};
use navak_providers::{
    AddressError, AddressPolicy, ApiUrl, AuthHeader, BoundKey, CheckError, CheckOutcome, Compat,
    Endpoint, ModelsError, NetClient, Secret,
};
use tokio::net::TcpListener;

const KEY: &str = "sk-fake-key-7f3a9c2e51d04b";

fn api(url: &str) -> ApiUrl {
    ApiUrl::parse(url, AddressPolicy::default()).unwrap()
}

fn key_for(endpoint: &Endpoint) -> BoundKey {
    BoundKey::entered_for(endpoint, Secret::from(KEY.to_owned())).unwrap()
}

fn client() -> NetClient {
    NetClient::with_timeout(Duration::from_secs(5)).unwrap()
}

fn assert_no_key(text: &str) {
    assert!(!text.contains(KEY), "the key leaked into: {text}");
}

#[tokio::test]
async fn voice_transcription_posts_only_to_the_chosen_provider() {
    let fake = Fake::start(Mode::Answer(Reply::new(
        200,
        r#"{"text":"test transcript"}"#,
    )))
    .await;
    let endpoint = Endpoint::new(Compat::OpenAiResponses, api(&fake.url("/v1")));
    let audio = b"OggS-fixture".to_vec();
    let target = Fake::start(Mode::Answer(Reply::new(200, "{}"))).await;
    let other = Endpoint::new(Compat::OpenAiResponses, api(&target.url("/v1")));
    let client = client();
    assert!(
        client
            .transcribe_ogg(&endpoint, &key_for(&other), "speech", audio.clone())
            .await
            .is_err()
    );
    assert!(
        client
            .transcribe_ogg(&endpoint, &key_for(&endpoint), "speech", vec![])
            .await
            .is_err()
    );
    assert!(fake.seen().is_empty());
    let transcript = client
        .transcribe_ogg(&endpoint, &key_for(&endpoint), "speech", audio.clone())
        .await
        .unwrap();
    assert_eq!(transcript, "test transcript");
    let seen = fake.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/v1/audio/transcriptions");
    assert_eq!(
        seen[0].header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    let body = String::from_utf8(seen[0].body.clone()).unwrap();
    for part in [
        "name=\"model\"",
        "speech",
        "name=\"file\"",
        "filename=\"voice.ogg\"",
        "OggS-fixture",
    ] {
        assert!(body.contains(part));
    }
    let mut redirect = Reply::new(307, "");
    redirect
        .headers
        .push(("Location".into(), target.url("/other")));
    let first = Fake::start(Mode::Answer(redirect)).await;
    let route = Endpoint::new(Compat::OpenAiResponses, api(&first.url("/v1")));
    assert!(
        client
            .transcribe_ogg(&route, &key_for(&route), "speech", audio)
            .await
            .is_err()
    );
    assert!(target.seen().is_empty());
}

#[tokio::test]
async fn check_should_send_one_small_anthropic_request_with_a_bearer_key() {
    let fake = Fake::start(Mode::Answer(Reply::new(200, ANTHROPIC_OK))).await;
    let endpoint = Endpoint::new(Compat::Anthropic, api(&fake.url("/anthropic/")));

    let report = client()
        .check(&endpoint, &key_for(&endpoint), "deepseek-chat")
        .await
        .unwrap();

    assert_eq!(report.outcome, CheckOutcome::Ok);
    assert_eq!(report.http_status, Some(200));
    assert_eq!(report.model, "deepseek-chat");
    let seen = fake.seen();
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/anthropic/v1/messages");
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert_eq!(request.header("x-api-key"), None);
    assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["model"], "deepseek-chat");
    assert_eq!(body["max_tokens"], 1);
    assert_no_key(&format!("{report:?}"));
}

#[tokio::test]
async fn check_should_send_the_key_in_x_api_key_when_asked() {
    let fake = Fake::start(Mode::Answer(Reply::new(200, ANTHROPIC_OK))).await;
    let endpoint =
        Endpoint::new(Compat::Anthropic, api(&fake.url(""))).with_auth(AuthHeader::XApiKey);

    let report = client()
        .check(&endpoint, &key_for(&endpoint), "m")
        .await
        .unwrap();

    assert_eq!(report.outcome, CheckOutcome::Ok);
    let request = &fake.seen()[0];
    assert_eq!(request.path, "/v1/messages");
    assert_eq!(request.header("x-api-key"), Some(KEY));
    assert_eq!(request.header("authorization"), None);
}

#[tokio::test]
async fn check_should_use_responses_with_a_bearer_key_whatever_the_auth_setting() {
    let fake = Fake::start(Mode::Answer(Reply::new(200, RESPONSES_OK))).await;
    let endpoint = Endpoint::new(Compat::OpenAiResponses, api(&fake.url("/v1")))
        .with_auth(AuthHeader::XApiKey);

    let report = client()
        .check(&endpoint, &key_for(&endpoint), "gpt-5-mini")
        .await
        .unwrap();

    assert_eq!(report.outcome, CheckOutcome::Ok);
    let request = &fake.seen()[0];
    assert_eq!(request.path, "/v1/responses");
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert_eq!(request.header("x-api-key"), None);
    assert_eq!(request.header("anthropic-version"), None);
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["model"], "gpt-5-mini");
    assert_eq!(body["max_output_tokens"], 16);
    assert_eq!(body["store"], false);
}

#[tokio::test]
async fn check_and_models_should_refuse_a_key_bound_to_another_origin_without_connecting() {
    let fake = Fake::start(Mode::Answer(Reply::new(200, ANTHROPIC_OK))).await;
    let endpoint = Endpoint::new(Compat::Anthropic, api(&fake.url("/anthropic")));
    let elsewhere = Endpoint::new(Compat::Anthropic, api("https://api.example.com/anthropic"));
    let other_port = Endpoint::new(
        Compat::Anthropic,
        api(&format!("http://127.0.0.1:{}", fake.port.wrapping_add(1))),
    );

    for key in [key_for(&elsewhere), key_for(&other_port)] {
        assert_eq!(
            client().check(&endpoint, &key, "m").await,
            Err(CheckError::KeyAddressMismatch)
        );
        assert_eq!(
            client().models(&endpoint, &key).await,
            Err(ModelsError::KeyAddressMismatch)
        );
    }
    assert_eq!(fake.connections(), 0);
}

#[tokio::test]
async fn check_should_refuse_a_bad_model_id_without_connecting() {
    let fake = Fake::start(Mode::Answer(Reply::new(200, ANTHROPIC_OK))).await;
    let endpoint = Endpoint::new(Compat::Anthropic, api(&fake.url("")));
    for model in ["", "--model", "a b", "m\u{202E}x", "m\"x"] {
        assert_eq!(
            client().check(&endpoint, &key_for(&endpoint), model).await,
            Err(CheckError::InvalidModel),
            "{model:?}"
        );
    }
    assert_eq!(fake.connections(), 0);
}

#[tokio::test]
async fn check_should_classify_error_answers_without_returning_the_body() {
    // Every body echoes the key, as a careless server might.
    let rows: &[(u16, String, CheckOutcome)] = &[
        (
            401,
            format!(r#"{{"error":"bad key {KEY}"}}"#),
            CheckOutcome::BadKey,
        ),
        (
            402,
            format!(r#"{{"error":{{"message":"Insufficient Balance {KEY}"}}}}"#),
            CheckOutcome::InsufficientFunds,
        ),
        (403, format!("forbidden {KEY}"), CheckOutcome::BadKey),
        (
            404,
            format!(r#"{{"error":{{"code":"model_not_found","message":"{KEY}"}}}}"#),
            CheckOutcome::ModelNotFound,
        ),
        (
            400,
            format!(r#"{{"error":{{"message":"Model Not Exist {KEY}"}}}}"#),
            CheckOutcome::ModelNotFound,
        ),
        (404, format!("no route {KEY}"), CheckOutcome::Other),
        (429, format!("slow down {KEY}"), CheckOutcome::RateLimited),
        (500, format!("boom {KEY}"), CheckOutcome::ServerError),
        (503, String::new(), CheckOutcome::ServerError),
        (529, String::new(), CheckOutcome::ServerError),
        (418, String::new(), CheckOutcome::Other),
    ];
    for (status, body, expected) in rows {
        let fake = Fake::start(Mode::Answer(Reply::new(*status, body))).await;
        let endpoint = Endpoint::new(Compat::Anthropic, api(&fake.url("")));
        let report = client()
            .check(&endpoint, &key_for(&endpoint), "m")
            .await
            .unwrap();
        assert_eq!(report.outcome, *expected, "status {status}");
        assert_eq!(report.http_status, Some(*status));
        assert_no_key(&format!("{report:?} {}", report.outcome));
    }
}

#[tokio::test]
async fn check_should_not_call_a_page_that_is_not_the_api_ok() {
    let bodies = [
        format!("<html><body>Welcome {KEY}</body></html>"),
        "{}".to_owned(),
        String::new(),
        // The other API's answer: right shape, wrong wire format.
        RESPONSES_OK.to_owned(),
    ];
    for body in bodies {
        let fake = Fake::start(Mode::Answer(Reply::new(200, &body))).await;
        let endpoint = Endpoint::new(Compat::Anthropic, api(&fake.url("")));
        let report = client()
            .check(&endpoint, &key_for(&endpoint), "m")
            .await
            .unwrap();
        assert_eq!(report.outcome, CheckOutcome::NotAnApi, "{body:?}");
        assert_eq!(report.http_status, Some(200));
        assert_no_key(&format!("{report:?}"));
    }
    let fake = Fake::start(Mode::Answer(Reply::new(200, ANTHROPIC_OK))).await;
    let endpoint = Endpoint::new(Compat::OpenAiResponses, api(&fake.url("")));
    let report = client()
        .check(&endpoint, &key_for(&endpoint), "m")
        .await
        .unwrap();
    assert_eq!(report.outcome, CheckOutcome::NotAnApi);
}

#[tokio::test]
async fn check_should_report_unreachable_when_nothing_listens() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let endpoint = Endpoint::new(Compat::Anthropic, api(&format!("http://127.0.0.1:{port}")));

    let report = client()
        .check(&endpoint, &key_for(&endpoint), "m")
        .await
        .unwrap();

    assert_eq!(report.outcome, CheckOutcome::Unreachable);
    assert_eq!(report.http_status, None);
}

#[tokio::test]
async fn check_should_report_unreachable_when_the_server_does_not_answer_in_time() {
    let fake = Fake::start(Mode::Silent).await;
    let endpoint = Endpoint::new(Compat::OpenAiResponses, api(&fake.url("")));
    let client = NetClient::with_timeout(Duration::from_millis(300)).unwrap();

    let started = Instant::now();
    let report = client
        .check(&endpoint, &key_for(&endpoint), "m")
        .await
        .unwrap();

    assert_eq!(report.outcome, CheckOutcome::Unreachable);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn models_should_stop_a_slow_body_at_the_total_time_limit() {
    let fake = Fake::start(Mode::Trickle {
        gap: Duration::from_millis(50),
    })
    .await;
    let endpoint = Endpoint::new(Compat::OpenAiResponses, api(&fake.url("")));
    let client = NetClient::with_timeout(Duration::from_millis(700)).unwrap();

    let started = Instant::now();
    let result = client.models(&endpoint, &key_for(&endpoint)).await;
    let took = started.elapsed();

    assert_eq!(
        result,
        Err(ModelsError::Request {
            outcome: CheckOutcome::Unreachable,
            http_status: Some(200)
        })
    );
    // Each byte arrives well within any per-read limit; only the total limit stops it.
    assert!(took >= Duration::from_millis(600), "took {took:?}");
    assert!(took < Duration::from_secs(3), "took {took:?}");
}

#[tokio::test]
async fn check_should_report_tls_when_the_handshake_fails() {
    let fake = Fake::start(Mode::Garbage).await;
    let endpoint = Endpoint::new(
        Compat::Anthropic,
        api(&format!("https://127.0.0.1:{}", fake.port)),
    );

    let report = client()
        .check(&endpoint, &key_for(&endpoint), "m")
        .await
        .unwrap();

    assert_eq!(report.outcome, CheckOutcome::Tls);
    assert_eq!(report.http_status, None);
}

/// Minimal DER encoding for a self-signed test certificate.
mod der {
    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = content.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len < 0x100 {
            out.extend_from_slice(&[0x81, len as u8]);
        } else {
            out.extend_from_slice(&[0x82, (len >> 8) as u8, len as u8]);
        }
        out.extend_from_slice(content);
        out
    }

    pub(super) fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
        tlv(0x30, &parts.concat())
    }

    fn set(parts: &[Vec<u8>]) -> Vec<u8> {
        tlv(0x31, &parts.concat())
    }

    fn oid(encoded: &[u8]) -> Vec<u8> {
        tlv(0x06, encoded)
    }

    pub(super) fn bit_string(bytes: &[u8]) -> Vec<u8> {
        tlv(0x03, &[&[0u8][..], bytes].concat())
    }

    /// AlgorithmIdentifier ecdsa-with-SHA256.
    pub(super) fn ecdsa_sha256() -> Vec<u8> {
        seq(&[oid(&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02])])
    }

    /// TBSCertificate of a v3 certificate for `localhost` / 127.0.0.1, issued by itself.
    pub(super) fn tbs(public_key: &[u8]) -> Vec<u8> {
        let name = seq(&[set(&[seq(&[
            oid(&[0x55, 0x04, 0x03]),
            tlv(0x0C, b"navak-test-self-signed"),
        ])])]);
        let validity = seq(&[tlv(0x17, b"250101000000Z"), tlv(0x17, b"491231235959Z")]);
        let spki = seq(&[
            seq(&[
                oid(&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01]),
                oid(&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]),
            ]),
            bit_string(public_key),
        ]);
        // subjectAltName: dNSName localhost, iPAddress 127.0.0.1.
        let san = seq(&[tlv(0x82, b"localhost"), tlv(0x87, &[127, 0, 0, 1])]);
        let extensions = tlv(
            0xA3,
            &seq(&[seq(&[oid(&[0x55, 0x1D, 0x11]), tlv(0x04, &san)])]),
        );
        seq(&[
            tlv(0xA0, &tlv(0x02, &[2])),
            tlv(0x02, &[0x01, 0x23, 0x45, 0x67]),
            ecdsa_sha256(),
            name.clone(),
            validity,
            name,
            spki,
            extensions,
        ])
    }
}

/// A TLS server on loopback with a freshly made self-signed certificate. Records the error
/// each handshake ended with.
fn self_signed_server() -> (u16, Arc<Mutex<Vec<String>>>) {
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let tbs = der::tbs(pair.public_key().as_ref());
    let signature = pair.sign(&rng, &tbs).unwrap();
    let cert = der::seq(&[
        tbs,
        der::ecdsa_sha256(),
        der::bit_string(signature.as_ref()),
    ]);

    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(cert)],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8.as_ref().to_vec())),
    )
    .unwrap();
    let config = Arc::new(config);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let errors_thread = errors.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let Ok(connection) = rustls::ServerConnection::new(config.clone()) else {
                return;
            };
            let mut tls = rustls::StreamOwned::new(connection, stream);
            let mut buffer = [0u8; 16];
            let outcome = match tls.read(&mut buffer) {
                Ok(_) => "handshake completed".to_owned(),
                Err(error) => format!("{error:?}"),
            };
            errors_thread.lock().unwrap().push(outcome);
        }
    });
    (port, errors)
}

#[tokio::test]
async fn check_should_report_tls_for_a_self_signed_certificate() {
    let (port, server_errors) = self_signed_server();
    for host in ["127.0.0.1", "localhost"] {
        let endpoint = Endpoint::new(Compat::Anthropic, api(&format!("https://{host}:{port}")));
        let report = client()
            .check(&endpoint, &key_for(&endpoint), "m")
            .await
            .unwrap();
        assert_eq!(report.outcome, CheckOutcome::Tls, "{host}");
        assert_eq!(report.http_status, None);
    }
    // The client hung up with an alert after seeing the certificate: the handshake itself
    // was sound, the certificate was refused.
    let seen = server_errors.lock().unwrap().clone();
    assert!(!seen.is_empty());
    for error in &seen {
        assert!(error.contains("AlertReceived"), "{error}");
    }
}

#[tokio::test]
async fn check_and_models_should_not_follow_redirects_to_another_host() {
    for status in [301, 302, 303, 307, 308] {
        let other = Fake::start(Mode::Answer(Reply::new(200, ANTHROPIC_OK))).await;
        let mut redirect = Reply::new(status, "");
        redirect
            .headers
            .push(("Location".into(), other.url("/v1/messages")));
        let first = Fake::start(Mode::Answer(redirect)).await;

        let endpoint = Endpoint::new(Compat::Anthropic, api(&first.url("")));
        let report = client()
            .check(&endpoint, &key_for(&endpoint), "m")
            .await
            .unwrap();
        assert_eq!(report.outcome, CheckOutcome::Other, "{status}");
        assert_eq!(report.http_status, Some(status));

        let models = client().models(&endpoint, &key_for(&endpoint)).await;
        assert_eq!(
            models,
            Err(ModelsError::Request {
                outcome: CheckOutcome::Other,
                http_status: Some(status)
            })
        );

        assert_eq!(first.seen().len(), 2);
        assert_eq!(
            other.connections(),
            0,
            "{status}: the target got a connection"
        );
    }
}

#[tokio::test]
async fn models_should_read_the_openai_format_from_the_default_path() {
    let fake = Fake::start(Mode::Answer(Reply::new(
        200,
        r#"{"object":"list","data":[{"id":"deepseek-chat","object":"model","owned_by":"deepseek"},{"id":"deepseek-reasoner","object":"model"}]}"#,
    )))
    .await;
    let endpoint = Endpoint::new(Compat::OpenAiResponses, api(&fake.url("/v1")));

    let models = client()
        .models(&endpoint, &key_for(&endpoint))
        .await
        .unwrap();

    let ids: Vec<&str> = models.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["deepseek-chat", "deepseek-reasoner"]);
    assert!(!models.truncated);
    let request = &fake.seen()[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/v1/models");
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
}

#[tokio::test]
async fn models_should_read_the_anthropic_format_from_the_default_path() {
    let fake = Fake::start(Mode::Answer(Reply::new(
        200,
        r#"{"data":[{"type":"model","id":"claude-sonnet-4-5","display_name":"Claude Sonnet 4.5","created_at":"2025-09-29T00:00:00Z"}],"has_more":false}"#,
    )))
    .await;
    let endpoint = Endpoint::new(Compat::Anthropic, api(&fake.url("/anthropic")))
        .with_auth(AuthHeader::XApiKey);

    let models = client()
        .models(&endpoint, &key_for(&endpoint))
        .await
        .unwrap()
        .models;

    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "claude-sonnet-4-5");
    assert_eq!(models[0].display_name.as_deref(), Some("Claude Sonnet 4.5"));
    let request = &fake.seen()[0];
    assert_eq!(request.path, "/anthropic/v1/models");
    assert_eq!(request.header("x-api-key"), Some(KEY));
    assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
}

#[tokio::test]
async fn models_should_use_its_own_address_on_the_same_origin_only() {
    let fake = Fake::start(Mode::Answer(Reply::new(200, r#"{"data":[{"id":"x"}]}"#))).await;
    let endpoint = Endpoint::new(Compat::Anthropic, api(&fake.url("/anthropic")))
        .with_models_url(api(&fake.url("/models")))
        .unwrap();

    let models = client()
        .models(&endpoint, &key_for(&endpoint))
        .await
        .unwrap();

    assert_eq!(models.models[0].id, "x");
    assert_eq!(fake.seen()[0].path, "/models");

    let foreign = Endpoint::new(Compat::Anthropic, api(&fake.url("")))
        .with_models_url(api("https://models.example.com/models"));
    assert_eq!(foreign, Err(AddressError::OtherOrigin));
    let other_port = Endpoint::new(Compat::Anthropic, api(&fake.url(""))).with_models_url(api(
        &format!("http://127.0.0.1:{}/models", fake.port.wrapping_add(1)),
    ));
    assert_eq!(other_port, Err(AddressError::OtherOrigin));
}

#[tokio::test]
async fn models_should_refuse_a_body_over_one_mebibyte() {
    let entry = r#"{"id":"model-with-a-reasonably-long-name-for-padding"},"#;
    let mut big = String::from(r#"{"data":["#);
    while big.len() <= navak_providers::net::MAX_MODELS_BODY {
        big.push_str(entry);
    }
    big.push_str(r#"{"id":"last"}]}"#);
    let mut fits = String::from(r#"{"data":["#);
    while fits.len() + entry.len() + 20 < navak_providers::net::MAX_MODELS_BODY {
        fits.push_str(entry);
    }
    fits.push_str(r#"{"id":"last"}]}"#);

    for length in [true, false] {
        let mut reply = Reply::new(200, &big);
        reply.length = length;
        let fake = Fake::start(Mode::Answer(reply)).await;
        let endpoint = Endpoint::new(Compat::OpenAiResponses, api(&fake.url("")));
        assert_eq!(
            client().models(&endpoint, &key_for(&endpoint)).await,
            Err(ModelsError::TooLarge),
            "content-length sent: {length}"
        );

        let mut reply = Reply::new(200, &fits);
        reply.length = length;
        let fake = Fake::start(Mode::Answer(reply)).await;
        let endpoint = Endpoint::new(Compat::OpenAiResponses, api(&fake.url("")));
        let models = client()
            .models(&endpoint, &key_for(&endpoint))
            .await
            .unwrap();
        assert_eq!(models.models.len(), 2, "content-length sent: {length}");
    }
}

#[tokio::test]
async fn models_should_classify_errors_without_the_body() {
    let rows: &[(u16, &str, ModelsError)] = &[
        (
            401,
            "denied",
            ModelsError::Request {
                outcome: CheckOutcome::BadKey,
                http_status: Some(401),
            },
        ),
        (
            402,
            "",
            ModelsError::Request {
                outcome: CheckOutcome::InsufficientFunds,
                http_status: Some(402),
            },
        ),
        (
            404,
            "",
            ModelsError::Request {
                outcome: CheckOutcome::Other,
                http_status: Some(404),
            },
        ),
        (
            429,
            "",
            ModelsError::Request {
                outcome: CheckOutcome::RateLimited,
                http_status: Some(429),
            },
        ),
        (
            502,
            "",
            ModelsError::Request {
                outcome: CheckOutcome::ServerError,
                http_status: Some(502),
            },
        ),
        (200, "<html>not json</html>", ModelsError::Malformed),
    ];
    for (status, body, expected) in rows {
        let body = format!("{body} {KEY}");
        let fake = Fake::start(Mode::Answer(Reply::new(*status, &body))).await;
        let endpoint = Endpoint::new(Compat::OpenAiResponses, api(&fake.url("")));
        let got = client().models(&endpoint, &key_for(&endpoint)).await;
        assert_eq!(got.as_ref(), Err(expected), "status {status}");
        let err = got.unwrap_err();
        assert_no_key(&format!("{err} {err:?}"));
    }
}

#[test]
fn types_should_not_print_the_key() {
    let endpoint = Endpoint::new(Compat::Anthropic, api("https://api.example.com"));
    let models_errors = [
        ModelsError::TooLarge,
        ModelsError::Malformed,
        ModelsError::KeyAddressMismatch,
        ModelsError::KeyNotSendable,
        ModelsError::Address(AddressError::OtherOrigin),
        ModelsError::Request {
            outcome: CheckOutcome::BadKey,
            http_status: Some(401),
        },
    ];
    let check_errors = [
        CheckError::KeyAddressMismatch,
        CheckError::InvalidModel,
        CheckError::KeyNotSendable,
        CheckError::Address(AddressError::Invalid),
    ];
    let key = key_for(&endpoint);
    let mut text = format!("{endpoint:?} {key:?} {:?} {}", key.secret(), key.secret());
    for err in &models_errors {
        text.push_str(&format!("{err} {err:?}"));
    }
    for err in &check_errors {
        text.push_str(&format!("{err} {err:?}"));
    }
    text.push_str(&format!("{:?}", NetClient::new().unwrap()));
    assert_no_key(&text);
}
