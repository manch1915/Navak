use super::*;
use crate::devices::push::Push;
use navak_remote::{DeviceStore as _, MachineId};
use navak_win::credential;

#[tokio::test]
async fn subscriptions_require_the_paired_device_and_stop_on_revoke() {
    let (devices, store, credentials) = paired_phones();
    let prefix = format!("NavakTest/phone-push-{}", uuid::Uuid::new_v4());
    let machine = MachineId(uuid::Uuid::new_v4().to_string());
    let push = Push::new(store.clone(), &machine, Some(&prefix));
    let mut devices = devices.with_push(push);
    let stop = CancellationToken::new();
    assert!(devices.bind_phone_push(ORIGIN_URL, &stop).is_none());
    let phone = Phone::start(devices.clone()).await;
    let post = |n: usize, op: Value| {
        phone
            .request(Method::POST, "/v1/push")
            .header("origin", ORIGIN_URL)
            .header("cookie", &credentials[n].0)
            .header("x-navak-device-proof", &credentials[n].1)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&op).unwrap())
    };
    let status = json!({"op":"status"});
    assert_eq!(
        body(post(0, status.clone()).send().await.unwrap()).await,
        json!({"enabled":false})
    );
    assert!(
        credential::list(&prefix).unwrap().is_empty(),
        "reading the controls created a key"
    );
    assert_eq!(
        phone
            .request(Method::POST, "/v1/push")
            .header("origin", ORIGIN_URL)
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let key = body(post(0, json!({"op":"key"})).send().await.unwrap()).await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let sub = json!({"op":"subscribe","application_key":key,"subscription":{
        "endpoint":"https://web.push.apple.com/unused-test-fixture",
        "keys":{"p256dh":"BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4","auth":"BTBZMqHH6r4Tts7J_aSIgg"}
    }});
    let mut other = sub.clone();
    other["subscription"]["endpoint"] = json!("https://example.test/other");
    assert_eq!(
        post(0, other).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let enrolled = body(post(0, sub.clone()).send().await.unwrap()).await;
    assert_eq!(enrolled["enabled"], true);
    assert_eq!(enrolled.as_object().unwrap().len(), 2);
    assert_eq!(enrolled["fingerprint"].as_str().unwrap().len(), 64);
    assert_eq!(
        body(post(0, sub.clone()).send().await.unwrap()).await,
        enrolled
    );
    assert_eq!(
        body(post(1, json!({"op":"remove"})).send().await.unwrap()).await,
        json!({"enabled":false})
    );
    assert_eq!(
        body(post(0, status.clone()).send().await.unwrap()).await,
        enrolled
    );
    let mut second = store
        .list()
        .unwrap()
        .into_iter()
        .find(|d| d.name == "Two")
        .unwrap();
    store.delete(&second.id).unwrap();
    second.scopes = [navak_remote::Scope::Send].into_iter().collect();
    store.insert(second).unwrap();
    assert_eq!(
        post(1, sub.clone()).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let broken = phone
        .request(Method::POST, "/v1/push")
        .header("origin", "https://elsewhere.test")
        .header("cookie", &credentials[0].0)
        .header("x-navak-device-proof", &credentials[0].1)
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(broken.status(), StatusCode::FORBIDDEN);
    let stale_remove = post(0, json!({"op":"remove","fingerprint":"0".repeat(64)}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_remove.status(), StatusCode::CONFLICT);
    let mismatched = phone
        .request(Method::POST, "/v1/device/forget")
        .header("origin", ORIGIN_URL)
        .header("cookie", &credentials[0].0)
        .header("x-navak-device-proof", &credentials[1].1)
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(mismatched.status(), StatusCode::UNAUTHORIZED);
    assert!(!mismatched.headers().contains_key(SET_COOKIE));
    assert_eq!(
        body(post(0, status.clone()).send().await.unwrap()).await,
        enrolled
    );
    let forget = || {
        phone
            .request(Method::POST, "/v1/device/forget")
            .header("origin", ORIGIN_URL)
            .header("cookie", &credentials[0].0)
            .header("x-navak-device-proof", &credentials[0].1)
            .header("content-type", "application/json")
            .body("{}")
    };
    let forgotten = forget().send().await.unwrap();
    assert_eq!(forgotten.status(), StatusCode::OK);
    assert_eq!(
        body(post(0, status.clone()).send().await.unwrap()).await,
        json!({"enabled":false})
    );
    assert_eq!(body(post(0, sub).send().await.unwrap()).await, enrolled);
    let mut limited = false;
    for _ in 0..64 {
        let status_code = post(0, status.clone()).send().await.unwrap().status();
        if status_code == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
        assert_eq!(status_code, StatusCode::OK);
    }
    assert!(limited);
    assert_eq!(forget().send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(credential::list(&prefix).unwrap().len(), 1);
    let id = store
        .list()
        .unwrap()
        .into_iter()
        .find(|d| d.name == "One")
        .unwrap()
        .id;
    devices
        .revoke(navak_ipc::DeviceRef {
            id: id.as_str().into(),
        })
        .await
        .unwrap();
    assert_eq!(
        post(0, status).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    stop.cancel();
    phone.close().await;
    let names = credential::list(&prefix).unwrap();
    assert_eq!(names.len(), 1);
    assert!(names[0].ends_with("/vapid"));
    credential::delete(&names[0]).unwrap();
}
