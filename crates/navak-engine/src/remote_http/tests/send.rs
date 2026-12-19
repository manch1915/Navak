use super::*;
use navak_remote::{DeviceStore, Scope, TokenHash};

#[tokio::test]
async fn phone_send_accepts_only_a_bounded_same_origin_submission_with_a_live_grant() {
    let (devices, store, credentials) = paired_phones();
    let phone = Phone::start(devices).await;
    let (cookie, proof) = &credentials[0];
    let token = format!("{}{proof}", cookie.strip_prefix("navak_device=").unwrap());
    let mut device = store.by_token_hash(TokenHash::of(&token)).unwrap().unwrap();
    let post = |path: &str| {
        phone
            .request(Method::POST, path)
            .header("origin", ORIGIN_URL)
            .header("content-type", "application/json")
            .header("cookie", cookie)
            .header("x-navak-device-proof", proof)
    };
    let valid = json!({"id":uuid::Uuid::new_v4().to_string(),"text":"ordinary",
                      "client_message_id":uuid::Uuid::new_v4().to_string()});
    let route = "/v1/send";
    assert_eq!(
        phone.post(route, &valid).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(route)
            .body(valid.to_string())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    store.delete(&device.id).unwrap();
    device.scopes = [Scope::Send].into_iter().collect();
    store.insert(device.clone()).unwrap();
    assert_eq!(
        post(route)
            .body(valid.to_string())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    store.delete(&device.id).unwrap();
    device.scopes = [Scope::Read, Scope::Send].into_iter().collect();
    store.insert(device.clone()).unwrap();
    for (request, status) in [
        (
            post("/v1/send?extra=1").body(valid.to_string()),
            StatusCode::BAD_REQUEST,
        ),
        (
            post(route)
                .header("x-navak-method", "sessions.send")
                .body(valid.to_string()),
            StatusCode::FORBIDDEN,
        ),
        (
            post(route)
                .header("origin", "https://other.test")
                .body(valid.to_string()),
            StatusCode::FORBIDDEN,
        ),
        (
            post(route).body("x".repeat(MAX_BODY + 1)),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        (
            post(route)
                .body(json!({"id":"invalid","text":"hi","client_message_id":"bad"}).to_string()),
            StatusCode::BAD_REQUEST,
        ),
        (post(route).body(valid.to_string()), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(request.send().await.unwrap().status(), status);
    }
    for extra in ["attachments", "delivery", "picks", "method", "decision"] {
        let mut body = valid.clone();
        body[extra] = json!([]);
        assert_eq!(
            post(route)
                .body(body.to_string())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    store.revoke(&device.id, 1).unwrap();
    assert_eq!(
        post(route)
            .body(valid.to_string())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    phone.close().await;
}
