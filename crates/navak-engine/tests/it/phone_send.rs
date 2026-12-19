//! One authenticated phone, a real loopback listener and the engine's test agent.

use crate::common::{TestEnv, eventually};
use navak_core::model::QueueStatus;
use navak_remote::{
    Clock, Device, DeviceId, DeviceKey, DeviceStore, DeviceToken, OsEntropy, Scope, SystemClock,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const ORIGIN: &str = "https://phone.test";

pub(crate) struct Phone {
    id: DeviceId,
    http: Client,
    port: u16,
    cookie: String,
    proof: String,
}

impl Phone {
    pub(crate) fn prepare(env: &mut TestEnv) -> TestResult<(Self, TcpListener)> {
        Self::with_scopes(env, &[Scope::Read, Scope::Send])
    }

    fn with_scopes(env: &mut TestEnv, scopes: &[Scope]) -> TestResult<(Self, TcpListener)> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        // The phone normally hides Windows TEMP. Give the engine separate temporary
        // folders so a real test project is visible without changing that policy.
        for (key, subdir) in [
            ("TEMP", "user/AppData/Local/Temp"),
            ("TMP", "user/AppData/Local/Temp"),
            ("LOCALAPPDATA", "user/AppData/Local"),
            ("APPDATA", "user/AppData/Roaming"),
            ("USERPROFILE", "user"),
            ("CLAUDE_CONFIG_DIR", "cli"),
            ("CODEX_HOME", "codex"),
        ] {
            let path = env.home().join(subdir);
            std::fs::create_dir_all(&path)?;
            env.extra_env.push((key.into(), path.display().to_string()));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let mut config = navak_core::config::Config::load(&env.config_path())?;
        config.remote.enabled = true;
        config.remote.port = port;
        config.remote.public_origin = ORIGIN.into();
        config.save(&env.config_path())?;

        Ok((Self::grant(env, port, scopes)?, listener))
    }

    fn grant(env: &TestEnv, port: u16, scopes: &[Scope]) -> TestResult<Self> {
        let db_path = env.db_path();
        std::fs::create_dir_all(db_path.parent().ok_or("missing data directory")?)?;
        let store = navak_store::Store::open(&db_path)?;
        let token = DeviceToken::generate(&OsEntropy)?;
        let now = SystemClock.now();
        let id = DeviceId::generate(&OsEntropy)?;
        store.insert(Device {
            id: id.clone(),
            name: "Fixture phone".into(),
            key: DeviceKey::from_bytes(&[1; 32]).ok_or("invalid fixture key")?,
            token_hash: token.hash(),
            scopes: scopes.iter().copied().collect(),
            created_at: now,
            last_seen_at: now,
            revoked_at: None,
        })?;
        let (cookie, proof) = token.expose().split_at(32);
        let phone = Phone {
            id,
            http: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()?,
            port,
            cookie: format!("navak_device={cookie}"),
            proof: proof.to_owned(),
        };
        Ok(phone)
    }

    pub(crate) async fn post(
        &self,
        path: &str,
        method: Option<&str>,
        params: &Value,
    ) -> TestResult<Value> {
        let response = self.response(path, method, params).await?;
        assert_eq!(response.status(), StatusCode::OK, "{path} {method:?}");
        Ok(serde_json::from_slice(&response.bytes().await?)?)
    }

    async fn response(
        &self,
        path: &str,
        method: Option<&str>,
        params: &Value,
    ) -> TestResult<reqwest::Response> {
        let mut request = self
            .http
            .post(format!("http://127.0.0.1:{}{path}", self.port))
            .header("host", "phone.test")
            .header("origin", ORIGIN)
            .header("content-type", "application/json")
            .header("cookie", &self.cookie)
            .header("x-navak-device-proof", &self.proof);
        if let Some(method) = method {
            request = request.header("x-navak-method", method);
        }
        Ok(request.body(serde_json::to_vec(params)?).send().await?)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_pending_reads_large_outbox_without_private_fields() -> TestResult {
    use navak_core::model::SessionClass;
    use navak_core::outbox::{NewOutboxEntry, TextSource};

    let mut env = TestEnv::new("phone-pending");
    let project = tempfile::Builder::new()
        .prefix("navak-phone-pending-")
        .tempdir()?;
    let (phone, listener) = Phone::with_scopes(&mut env, &[Scope::Approve])?;
    let mut visible = env.new_session();
    visible.cwd = project.path().display().to_string();
    let mut hidden = env.new_session();
    hidden.cwd = project
        .path()
        .join("scratch-workspaces")
        .display()
        .to_string();
    std::fs::create_dir(&hidden.cwd)?;
    let mut internal = env.new_session();
    internal.cwd.clone_from(&visible.cwd);
    internal.class = SessionClass::Background;
    let store = navak_store::Store::open(env.db_path())?;
    let at = store
        .call(move |db| {
            let id = db.create_session(&visible)?.id;
            db.set_custom_title(&id, Some("Fixture"))?;
            let private = db.create_session(&hidden)?.id;
            let background = db.create_session(&internal)?.id;
            let at = jiff::Timestamp::now().as_millisecond() - 2000;
            for i in 0..1028 {
                let session = match i {
                    0..513 => &id,
                    513 => &background,
                    _ => &private,
                };
                db.enqueue_outbox(&NewOutboxEntry {
                    idempotency_key: format!("fixture-{i}"),
                    session_id: session.clone(),
                    class: if i == 512 { "private_rule" } else { "message" }.into(),
                    recipient: "private-recipient".into(),
                    text: "private-content".into(),
                    source: TextSource::Agent,
                    translation: None,
                    cwd: None,
                    created_at: at + i,
                })?;
            }
            Ok(at)
        })
        .await?;
    drop(store);
    drop(listener);
    env.start_engine().await;
    let mut before = Value::Null;
    for i in [512, 511] {
        let page = phone
            .post(
                "/v1/read",
                Some("phone.pending"),
                &json!({"before":before,"limit":1}),
            )
            .await?;
        let cursor = page["next_cursor"]
            .as_str()
            .ok_or("missing visible continuation")?;
        assert_eq!(cursor.len(), 60);
        assert_ne!(before.as_str(), Some(cursor));
        let action = &page["items"][0]["action"];
        assert_eq!(
            page,
            json!({"items":[{"kind":"outbox","at":at+i,"title":"Fixture","action":action}],"next_cursor":cursor})
        );
        assert_eq!(action["label"], if i == 512 { "" } else { "message" });
        assert_eq!(action["reference"].as_str().map(str::len), Some(12));
        assert!(!page.to_string().contains("private"));
        let body = json!({"ticket":action["ticket"]});
        let (a, b) = tokio::try_join!(
            phone.response("/v1/reject", None, &body),
            phone.response("/v1/reject", None, &body)
        )?;
        let mut codes = [a.status().as_u16(), b.status().as_u16()];
        codes.sort();
        assert_eq!(codes, [200, 409]);
        before = Value::String(cursor.into());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_reject_reaches_the_fake_agent_once_and_never_accepts_another_grant() -> TestResult {
    use navak_core::{
        model::AgentKind,
        request::{RequestAnswer, RequestDecision},
    };
    let mut env = TestEnv::new("phone-reject");
    let project = tempfile::Builder::new()
        .prefix("navak-phone-decision-")
        .tempdir()?;
    let (phone, listener) = Phone::with_scopes(&mut env, &[Scope::Approve])?;
    let other = Phone::grant(&env, phone.port, &[Scope::Approve])?;
    let reader = Phone::grant(&env, phone.port, &[Scope::Read, Scope::Send])?;
    let codex = crate::reviews::fake_codex(&env, "phone-refusal");
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.into(),
        codex.display().to_string(),
    ));
    let store = navak_store::Store::open(env.db_path())?;
    drop(listener);
    env.start_engine().await;
    let client = env.client().await;
    let mut session = env.new_session();
    session.agent = AgentKind::Codex;
    session.cwd = project.path().display().to_string();
    let id = client.create_session(session).await?.id;
    let mut events = client.events();
    client.subscribe(Some(id.clone())).await?;
    client.send(id.clone(), "ask", false).await?;
    let request = crate::common::next_event(&mut events, &mut Vec::new(), |event| match event {
        navak_ipc::Event::RequestOpened { request } => Some(request.id.clone()),
        _ => None,
    })
    .await;
    let page = phone
        .post("/v1/read", Some("phone.pending"), &json!({}))
        .await?;
    let body = json!({"ticket":page["items"][0]["action"]["ticket"]});
    assert_eq!(
        reader.response("/v1/reject", None, &body).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        other.response("/v1/reject", None, &body).await?.status(),
        StatusCode::CONFLICT
    );
    let target = id.clone();
    store
        .call(move |db| db.set_custom_title(&target, Some("Changed")))
        .await?;
    assert_eq!(
        phone.response("/v1/reject", None, &body).await?.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(client.requests(Some(id.clone())).await?.len(), 1);
    let page = phone
        .post("/v1/read", Some("phone.pending"), &json!({}))
        .await?;
    assert_eq!(page["items"][0]["title"], "Changed");
    let fresh = json!({"ticket":page["items"][0]["action"]["ticket"]});
    let (a, b) = tokio::try_join!(
        phone.response("/v1/reject", None, &fresh),
        phone.response("/v1/reject", None, &fresh)
    )?;
    let mut codes = [a.status().as_u16(), b.status().as_u16()];
    codes.sort();
    assert_eq!(codes, [200, 409]);
    assert!(
        client
            .answer_request(request, RequestAnswer::new(RequestDecision::AllowOnce))
            .await
            .is_err()
    );
    eventually("one decline at the synthetic adapter", || async {
        let log = std::fs::read_to_string(codex.with_extension("exe.log")).ok()?;
        (log.lines().filter(|s| *s == "decision decline").count() == 1
            && !log.lines().any(|s| s == "decision accept"))
        .then_some(())
    })
    .await;
    assert!(client.requests(Some(id)).await?.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_lists_its_session_sends_once_and_reads_the_agents_answer() -> TestResult {
    let mut env = TestEnv::new("phone-send");
    let project = tempfile::Builder::new()
        .prefix("navak-phone-project-")
        .tempdir()?;
    let (phone, listener) = Phone::prepare(&mut env)?;
    let history = env.home().join("history");
    std::fs::write(
        format!("{}.transcripts", env.fake.display()),
        history.to_string_lossy().as_bytes(),
    )?;
    let mut draft = env.new_session();
    draft.cwd = project.path().display().to_string();
    let store = navak_store::Store::open(env.db_path())?;
    let id = store
        .call(move |db| {
            let session = db.create_session(&draft)?;
            db.set_custom_title(&session.id, Some("Phone fixture"))?;
            Ok(session.id)
        })
        .await?;
    drop(store);
    drop(listener);
    let first = env.start_engine().await;
    let list = phone
        .post("/v1/read", Some("sessions.list"), &json!({"limit":10}))
        .await?;
    assert_eq!(list["sessions"][0]["id"], id.as_str());
    assert_eq!(list["sessions"][0]["title"], "Phone fixture");

    let operation = uuid::Uuid::new_v4().to_string();
    let message = "hello from the phone";
    let params = json!({"id":id,"text":message,"client_message_id":operation});
    let receipt = json!({"accepted":true,"client_message_id":operation});
    let (a, b) = tokio::try_join!(
        phone.post("/v1/send", None, &params),
        phone.post("/v1/send", None, &params),
    )?;
    assert_eq!(a, receipt);
    assert_eq!(b, receipt);
    let desktop = env.client().await;
    eventually("the phone turn to finish", || async {
        desktop
            .queue(id.clone())
            .await
            .ok()?
            .iter()
            .any(|item| item.status == QueueStatus::Done)
            .then_some(())
    })
    .await;
    desktop.shutdown_engine().await?;
    assert!(env.wait_engine_exit(first).await.success());
    env.start_engine().await;
    assert_eq!(phone.post("/v1/send", None, &params).await?, receipt);
    let transcript = phone
        .post(
            "/v1/read",
            Some("sessions.transcript"),
            &json!({"id":id,"limit":10}),
        )
        .await?;
    assert_eq!(
        transcript["messages"],
        json!([
            {"role":"user","text":message},
            {"role":"assistant","text":"echo: hello from the phone"}
        ])
    );
    assert_eq!(env.client().await.queue(id).await?.len(), 1);
    assert_eq!(
        env.fake_log()
            .iter()
            .filter(|s| s.as_str() == "user hello from the phone")
            .count(),
        1
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_permission_review_delivers_one_exact_decision() -> TestResult {
    exercise_permission_card(PermissionFixture::Listing).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_permission_review_requires_the_second_receipt() -> TestResult {
    exercise_permission_card(PermissionFixture::Status).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_permission_review_keeps_outside_paths_on_desktop() -> TestResult {
    exercise_permission_card(PermissionFixture::Outside).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_permission_review_rechecks_an_owner_deny_before_delivery() -> TestResult {
    exercise_permission_card(PermissionFixture::PolicyDenied).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_permission_review_invalidates_an_unrelated_rule_edit() -> TestResult {
    exercise_permission_card(PermissionFixture::RuleEdit).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_permission_review_invalidates_a_replaced_operand() -> TestResult {
    exercise_permission_card(PermissionFixture::ReplacedOperand).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_permission_review_invalidates_a_replaced_marker() -> TestResult {
    exercise_permission_card(PermissionFixture::ReplacedMarker).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_permission_review_invalidates_a_replaced_working_directory() -> TestResult {
    exercise_permission_card(PermissionFixture::ReplacedWorkingDirectory).await
}

#[derive(PartialEq)]
enum PermissionFixture {
    RuleEdit,
    ReplacedOperand,
    ReplacedMarker,
    ReplacedWorkingDirectory,
    PolicyDenied,
    Listing,
    Status,
    Outside,
}

async fn exercise_permission_card(fixture: PermissionFixture) -> TestResult {
    let multiline = matches!(
        fixture,
        PermissionFixture::Status | PermissionFixture::PolicyDenied | PermissionFixture::RuleEdit
    );
    const REVIEW: &str = "/v1/permission/review";
    const CONFIRM: &str = "/v1/permission/confirm";
    const ALLOW: &str = "/v1/permission/allow-once";
    let mut env = TestEnv::new("phone-permission");
    let project = tempfile::Builder::new()
        .prefix("navak-phone-project-")
        .tempdir()?;
    let (phone, listener) = Phone::with_scopes(&mut env, &[Scope::Approve])?;
    let other = Phone::grant(&env, phone.port, &[Scope::Approve])?;
    let reader = Phone::grant(&env, phone.port, &[Scope::Read])?;
    let fake = crate::reviews::fake_codex(&env, "permission");
    let work = project.path().join("work");
    std::fs::create_dir(&work)?;
    let cwd = work.display().to_string();
    if fixture == PermissionFixture::ReplacedMarker {
        std::fs::create_dir(work.join(".git"))?;
    }
    std::fs::write(fake.with_extension("exe.phone-project"), &cwd)?;
    std::fs::create_dir(work.join("folder with spaces"))?;
    if fixture == PermissionFixture::Outside {
        std::fs::write(fake.with_extension("exe.phone-outside"), "")?;
    }
    let installed = env.home().join("fixture programs");
    std::fs::create_dir_all(installed.join("PowerShell/7"))?;
    // A pinned ordinary file models the installed wrapper. The fake simply
    // records the answer; this is deliberately not an executable.
    std::fs::write(installed.join("PowerShell/7/pwsh.exe"), b"fixture")?;
    env.extra_env
        .push(("ProgramFiles".into(), installed.display().to_string()));
    if multiline {
        std::fs::write(fake.with_extension("exe.phone-multiline"), "")?;
    }
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.into(),
        fake.display().to_string(),
    ));
    drop(listener);
    env.start_engine().await;
    let client = env.client().await;
    let mut session = env.new_session();
    session.agent = navak_core::model::AgentKind::Codex;
    session.cwd = project.path().display().to_string();
    let id = client.create_session(session).await?.id;
    let mut events = client.events();
    client.subscribe(Some(id.clone())).await?;
    client.send(id.clone(), "ask", false).await?;
    let actual = crate::common::next_event(&mut events, &mut Vec::new(), |event| match event {
        navak_ipc::Event::RequestOpened { request } => Some(request.input.clone()),
        _ => None,
    })
    .await;
    let page = phone
        .post("/v1/read", Some("phone.pending"), &json!({}))
        .await?;
    let action = &page["items"][0]["action"];
    let listed = json!({"ticket":action["ticket"]});
    assert_eq!(
        reader.response(REVIEW, None, &listed).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        other.response(REVIEW, None, &listed).await?.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        phone.response(ALLOW, None, &listed).await?.status(),
        StatusCode::CONFLICT
    );
    if fixture == PermissionFixture::Outside {
        let rejected = phone.response(REVIEW, None, &listed).await?;
        assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!rejected.text().await?.contains("outside"));
        assert_eq!(client.requests(Some(id.clone())).await?.len(), 1);
        assert_eq!(
            phone.post("/v1/reject", None, &listed).await?,
            json!({"rejected":true})
        );
        return Ok(());
    }
    let review = phone.post(REVIEW, None, &listed).await?;
    assert_eq!(review["reference"], action["reference"]);
    assert_eq!(review["tool"], "commandExecution");
    assert_eq!(
        serde_json::from_str::<Value>(review["input"].as_str().ok_or("missing input")?)?,
        actual
    );
    assert_eq!(
        phone
            .response(
                REVIEW,
                None,
                &json!({"ticket":listed["ticket"],"always":true})
            )
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    let other_list = other
        .post("/v1/read", Some("phone.pending"), &json!({}))
        .await?;
    let other_review = other
        .post(
            REVIEW,
            None,
            &json!({"ticket":other_list["items"][0]["action"]["ticket"]}),
        )
        .await?;
    let store = navak_store::Store::open(env.db_path())?;
    store.revoke(&other.id, SystemClock.now())?;
    assert_eq!(
        other
            .response(
                if multiline { CONFIRM } else { ALLOW },
                None,
                &json!({"ticket":other_review["ticket"]})
            )
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let t = review["ticket"].as_str().ok_or("missing ticket")?;
    let receipt = if multiline {
        assert_eq!(review["confirmation"], "twice");
        let suffix = t.strip_prefix("r1.").ok_or("missing review prefix")?;
        let forged = json!({"ticket":format!("a1.{suffix}")});
        assert_eq!(
            phone.response(ALLOW, None, &forged).await?.status(),
            StatusCode::CONFLICT
        );
        let confirmed = phone.post(CONFIRM, None, &json!({"ticket":t})).await?;
        assert_eq!(confirmed["reference"], action["reference"]);
        confirmed["ticket"].clone()
    } else {
        assert_eq!(review["confirmation"], "once");
        review["ticket"].clone()
    };
    assert!(receipt.as_str().is_some_and(|s| s.starts_with("a1.")));
    let mut body = json!({"ticket":receipt});
    match fixture {
        PermissionFixture::RuleEdit => {
            client.rules_save("version = 1\n[[rule]]\nid='fixture-unrelated'\ntool='Bash'\naction='deny'\ncommand='git push --force'\n".into()).await?;
        }
        PermissionFixture::ReplacedOperand | PermissionFixture::ReplacedMarker => {
            let name = if fixture == PermissionFixture::ReplacedMarker {
                ".git"
            } else {
                "folder with spaces"
            };
            std::fs::rename(work.join(name), work.join("previous"))?;
            std::fs::create_dir(work.join(name))?;
        }
        PermissionFixture::ReplacedWorkingDirectory => {
            std::fs::rename(&work, project.path().join("previous"))?;
            std::fs::create_dir_all(work.join("folder with spaces"))?;
        }
        _ => {}
    }
    if matches!(
        fixture,
        PermissionFixture::RuleEdit
            | PermissionFixture::ReplacedOperand
            | PermissionFixture::ReplacedWorkingDirectory
            | PermissionFixture::ReplacedMarker
    ) {
        assert_eq!(
            phone.response(ALLOW, None, &body).await?.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(client.requests(Some(id.clone())).await?.len(), 1);
        if multiline {
            assert_eq!(
                phone
                    .response(CONFIRM, None, &json!({"ticket":t}))
                    .await?
                    .status(),
                StatusCode::CONFLICT
            );
        }
        let fresh = phone.post(REVIEW, None, &listed).await?;
        body = json!({"ticket":fresh["ticket"]});
        if multiline {
            let confirmed = phone.post(CONFIRM, None, &body).await?;
            body = json!({"ticket":confirmed["ticket"]});
        }
    }
    if fixture == PermissionFixture::PolicyDenied {
        client.rules_save("version = 1\n[[rule]]\nid='fixture-deny'\ntool='Bash'\naction='deny'\ncommand='git status'\n".into()).await?;
        assert_eq!(
            phone.response(ALLOW, None, &body).await?.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(client.requests(Some(id.clone())).await?.len(), 1);
        assert_eq!(
            phone.post("/v1/reject", None, &listed).await?,
            json!({"rejected":true})
        );
        return Ok(());
    }
    assert_eq!(client.requests(Some(id.clone())).await?.len(), 1);
    assert_eq!(
        phone.post(ALLOW, None, &body).await?,
        json!({"allowed_once":true})
    );
    assert_eq!(
        phone.response(ALLOW, None, &body).await?.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        phone.response("/v1/reject", None, &listed).await?.status(),
        StatusCode::CONFLICT
    );
    eventually("one accept at the synthetic adapter", || async {
        let log = std::fs::read_to_string(fake.with_extension("exe.log")).ok()?;
        (log.lines()
            .filter(|line| line.starts_with("decision "))
            .collect::<Vec<_>>()
            == ["decision accept"])
        .then_some(())
    })
    .await;
    assert!(client.requests(Some(id)).await?.is_empty());
    Ok(())
}
