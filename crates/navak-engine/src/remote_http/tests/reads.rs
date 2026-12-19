use super::*;
use crate::{devices::reads::Source, secrets::Masking};
use navak_core::model::{AgentKind, NewSession, SessionClass};
use navak_remote::{DeviceStore, Scope};
use std::path::Path;

const PUBLIC_ID: &str = "81dcad36-a74a-4963-b5ba-023e012352d5";
// A worktree checkout has a .git file, which the real phone intentionally hides.
// Give each public fixture its own directory marker and keep it alive for the test.
fn visible_project() -> tempfile::TempDir {
    let binary = std::env::current_exe().unwrap();
    let folders = navak_sessions::folders::FolderCache::system();
    for base in [binary.parent(), Some(Path::new(env!("CARGO_MANIFEST_DIR")))]
        .into_iter()
        .flatten()
    {
        let Ok(project) = tempfile::Builder::new()
            .prefix("navak-phone-project-")
            .tempdir_in(base)
        else {
            continue;
        };
        if std::fs::create_dir(project.path().join(".git")).is_err() {
            continue;
        }
        let visible = navak_files::Root::pin_local_dir(project.path())
            .ok()
            .and_then(|held| held.launch_path().ok())
            .is_some_and(|plain| {
                plain
                    .to_str()
                    .is_some_and(|path| folders.visible_plain_project_name(path))
            });
        if visible {
            return project;
        }
    }
    panic!("phone test requires a visible project under the test executable or crate directory");
}

fn add_session(store: &Store, agent: AgentKind, title: &str) -> (String, tempfile::TempDir) {
    let project = visible_project();
    let cwd = project.path().display().to_string();
    let title = title.to_owned();
    let id = store
        .call_blocking(move |db| {
            let session = db.create_session(&NewSession {
                agent,
                cwd,
                title: None,
                class: SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: Some("hidden-profile".into()),
                provider: None,
            })?;
            db.set_custom_title(&session.id, Some(&title))?;
            db.set_agent_session_id(&session.id, PUBLIC_ID)?;
            Ok(session.id.0)
        })
        .unwrap();
    (id, project)
}

impl Phone {
    fn read(
        &self,
        method: &str,
        auth: &(String, String),
        params: &Value,
    ) -> reqwest::RequestBuilder {
        self.request(Method::POST, "/v1/read")
            .header("origin", ORIGIN_URL)
            .header("x-navak-method", method)
            .header("x-navak-device-proof", auth.1.as_str())
            .header("cookie", auth.0.as_str())
            .header("content-type", "application/json")
            .body(serde_json::to_vec(params).unwrap())
    }
}

async fn pipe_hello(devices: &Devices, frame: &[u8]) -> Value {
    let mut config = ServerConfig::new("fixture");
    let pipe_name = format!(r"\\.\pipe\navak-hello-test-{}", uuid::Uuid::new_v4());
    config.pipe_name.clone_from(&pipe_name);
    let server = Server::bind(config, EventBus::new()).unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(server.serve(
        Arc::new(DesktopHandler(devices.clone())),
        stop.clone().cancelled_owned(),
    ));
    let mut pipe = tokio::net::windows::named_pipe::ClientOptions::new()
        .open(pipe_name)
        .unwrap();
    pipe.write_all(frame).await.unwrap();
    pipe.write_all(b"\n").await.unwrap();
    let mut lines = BufReader::new(pipe).lines();
    let welcome = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    drop(lines);
    stop.cancel();
    task.await.unwrap().unwrap();
    serde_json::from_str(&welcome).unwrap()
}

#[tokio::test]
async fn pipe_and_paired_phone_accept_the_same_hello_and_keep_the_phone_byte_limit() {
    let (devices, _, credentials) = paired_phones();
    let phone = Phone::start(devices.clone()).await;
    let post = |frame| {
        phone
            .request(Method::POST, "/v1/device")
            .header("origin", ORIGIN_URL)
            .header("content-type", "application/json")
            .header("cookie", credentials[0].0.as_str())
            .header("x-navak-device-proof", credentials[0].1.as_str())
            .body(frame)
    };
    let hello = |major, minor| {
        serde_json::to_vec(&json!({"id":7, "method":"hello", "params":{
            "client_name":"fixture", "client_version":"0", "protocol_version":{"major":major,"minor":minor}
        }})).unwrap()
    };
    for (major, minor, size, status) in [
        (PROTOCOL_VERSION.major, 0, MAX_BODY, StatusCode::OK),
        (PROTOCOL_VERSION.major, u32::MAX, 0, StatusCode::OK),
        (
            PROTOCOL_VERSION.major + 1,
            0,
            0,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            PROTOCOL_VERSION.major,
            0,
            MAX_BODY + 1,
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let mut frame = hello(major, minor);
        frame.resize(size.max(frame.len()), b' ');
        let pipe = pipe_hello(&devices, &frame).await;
        let http = post(frame).send().await.unwrap();
        assert_eq!(http.status(), status);
        let http = body(http).await;
        if major == PROTOCOL_VERSION.major {
            assert_eq!(pipe["result"]["protocol_version"], json!(PROTOCOL_VERSION));
        } else {
            assert_eq!(pipe["error"]["code"], "unsupported_version");
        }
        if status == StatusCode::OK {
            assert_eq!(http["id"], pipe["id"]);
            assert_eq!(
                http["result"]["protocol_version"],
                pipe["result"]["protocol_version"]
            );
            assert_eq!(http["result"]["device"]["name"], "One");
        } else {
            assert_eq!(http, json!({}));
        }
    }
    for frame in [
        b"{}{}".as_slice(),
        b"[]",
        br#"{"id":1,"method":"engine.status"}"#,
    ] {
        assert!(pipe_hello(&devices, frame).await.get("error").is_some());
        assert_eq!(
            post(frame.to_vec()).send().await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    phone.close().await;
}

fn transcript(root: &Path, project: &Path, records: &[Value]) {
    let cwd = project.to_str().unwrap();
    let folder = root.join(navak_agents::claude::transcript::encode_cwd(cwd));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join(format!("{PUBLIC_ID}.jsonl")),
        records
            .iter()
            .map(|record| {
                let mut record = record.clone();
                record["sessionId"] = json!(PUBLIC_ID);
                record["cwd"] = json!(cwd);
                record.to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
}

#[tokio::test]
async fn phone_reads_only_masked_titles_and_top_level_chat_through_the_real_listener() {
    let (devices, store, credentials) = paired_phones();
    let folder = tempfile::tempdir().unwrap();
    let masking = Masking::detached();
    let secret = "made-up-palindrome-private-marker";
    let title = format!("{}{}", "t".repeat(245), secret);
    let (id, project) = add_session(&store, AgentKind::Claude, &title);
    transcript(
        folder.path(),
        project.path(),
        &[
            json!({"type":"user","message":{"role":"user","content": "hello\n\nAttached files:\n- private: C:\\private-fixture\\doc.txt\n\n(Attachments no longer available: private)"}}),
            json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hidden-thinking"},
            {"type":"tool_use","input":{"command":"hidden-command"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","content":[{"type":"text","text":"hidden-tool-output"}]}]}}),
            json!({"type":"assistant","isSidechain":true,"message":{"content":"hidden-child"}}),
            json!({"type":"user","message":{"content":"<task-notification>hidden-task</task-notification>"}}),
            json!({"type":"user","message":{"content":"a sentence <agent-message sender=\"x\">hidden-agent</agent-message>"}}),
            json!({"type":"user","message":{"content":[{"type":"text","text":"before <tools-used-"},
                {"type":"text","text":"before-summary>hidden-tool</tools-used-before-summary>"}]}}),
            json!({"type":"user","message":{"content":"<scheduled-task name=\"fixture\">hidden-run</scheduled-task>"}}),
            json!({"type":"user","message":{"content":"before <local-command-stdout>hidden-stdout</local-command-stdout>"}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"visible password="},{"type":"text","text":"private-legacy-value "},{"type":"text","text":secret}]}}),
            json!({"type":"user","message":{"content":format!("{}{}","u".repeat(2040),secret)}}),
        ],
    );
    let phone = Phone::start(devices.with_phone_reads(Source::new(
        masking.clone(),
        Some(folder.path().to_owned()),
        None,
    )))
    .await;
    masking.learn(secret);
    let auth = &credentials[0];
    let list = phone
        .read("sessions.list", auth, &json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let row = body(list).await["sessions"][0].clone();
    assert!(row["id"] == id && row["state"] == "asleep" && row.as_object().unwrap().len() == 4);
    let shown = row["title"].as_str().unwrap();
    assert!(shown.starts_with(&"t".repeat(245)) && !shown.contains("made-up"));
    let first = phone
        .read("sessions.transcript", auth, &json!({"id":id,"limit":2}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let newest = body(first).await;
    let items = newest["messages"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(
        items[0]["role"] == "assistant"
            && items[0]["text"].as_str().unwrap().starts_with("visible ")
    );
    assert!(items[1]["role"] == "user" && items[1]["text"].as_str().unwrap().len() <= 2048);
    for forbidden in [
        "made-up",
        "private-legacy-value",
        "hidden-",
        "private-fixture",
        "command",
        "profile",
    ] {
        assert!(!newest.to_string().contains(forbidden));
    }
    let older = phone
        .read(
            "sessions.transcript",
            auth,
            &json!({"id":id,"before":newest["next_cursor"]}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        body(older).await,
        json!({"messages":[{"role":"user","text":"hello"}],"next_cursor":null})
    );
    assert_eq!(
        phone
            .read(
                "sessions.transcript",
                auth,
                &json!({"id":id,"before":"9.Zm9v"})
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    phone.close().await;
}

#[tokio::test]
async fn phone_read_rejects_mutations_bad_parameters_missing_proof_wrong_scope_and_revocation() {
    let (devices, store, credentials) = paired_phones();
    let auth = &credentials[0];
    let hash = navak_remote::TokenHash::of(&format!(
        "{}{}",
        auth.0.strip_prefix("navak_device=").unwrap(),
        auth.1
    ));
    let mut initial = store.by_token_hash(hash).unwrap().unwrap();
    let phone =
        Phone::start(devices.with_phone_reads(Source::new(Masking::detached(), None, None))).await;
    for (method, params, status) in [
        (
            "sessions.send",
            json!({"text":"unused"}),
            StatusCode::FORBIDDEN,
        ),
        (
            "files.read",
            json!({"path":"unused"}),
            StatusCode::FORBIDDEN,
        ),
        (
            "sessions.list",
            json!({"limit":51}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "sessions.transcript",
            json!({"id":"../../outside"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "sessions.list",
            json!({"path":"unused"}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            phone
                .read(method, auth, &params)
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
    }
    assert_eq!(
        phone
            .read(
                "sessions.list",
                &(auth.0.clone(), String::new()),
                &json!({})
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    store.delete(&initial.id).unwrap();
    initial.scopes = [Scope::Send].into_iter().collect();
    store.insert(initial.clone()).unwrap();
    assert_eq!(
        phone
            .read("sessions.list", auth, &json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        phone
            .read("queue.list", auth, &json!({"id": PUBLIC_ID}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    store.revoke(&initial.id, 1).unwrap();
    assert_eq!(
        phone
            .read("sessions.list", auth, &json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        phone
            .read("queue.list", auth, &json!({"id": PUBLIC_ID}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    phone.close().await;
}

#[tokio::test]
async fn phone_read_pages_codex_rollouts_without_starting_an_agent_and_charges_the_read_budget() {
    let (devices, store, credentials) = paired_phones();
    let temp = tempfile::tempdir().unwrap();
    let (id, project) = add_session(&store, AgentKind::Codex, "codex");
    let session = store
        .call_blocking({
            let id = navak_core::model::SessionId(id.clone());
            move |db| db.session(&id)
        })
        .unwrap();
    let stamp = jiff::Timestamp::from_millisecond(session.created_at)
        .unwrap()
        .to_string();
    let day = temp.path().join(stamp[..10].replace('-', "/"));
    std::fs::create_dir_all(&day).unwrap();
    let file = day.join(format!(
        "rollout-{}T00-00-00-{PUBLIC_ID}.jsonl",
        &stamp[..10]
    ));
    let lines = [
        json!({"type":"session_meta","payload":{"id":PUBLIC_ID,"cwd":project.path(),"source":"cli"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"hidden"}]}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","output":"hidden"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>hidden"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ready"}]}}),
    ];
    std::fs::write(
        &file,
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let phone = Phone::start(devices.with_phone_reads(Source::new(
        Masking::detached(),
        None,
        Some(temp.path().to_owned()),
    )))
    .await;
    let auth = &credentials[0];
    let history = phone
        .read("sessions.transcript", auth, &json!({"id":id}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        body(history).await,
        json!({"messages":[{"role":"assistant","text":"ready"}],"next_cursor":null})
    );
    // Correct-looking names alone do not establish thread ownership.
    let original = std::fs::read_to_string(&file).unwrap();
    let other = uuid::Uuid::new_v4().to_string();
    for foreign in [
        original.replacen(PUBLIC_ID, &other, 1),
        original.replacen(
            &json!(project.path()).to_string(),
            &json!(r"C:\other-project").to_string(),
            1,
        ),
        original.replacen("\"cli\"", "\"subagent\"", 1),
    ] {
        std::fs::write(&file, foreign).unwrap();
        let denied = phone
            .read("sessions.transcript", auth, &json!({"id":id}))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!body(denied).await.to_string().contains("ready"));
    }
    std::fs::write(&file, original).unwrap();
    let alias = temp.path().join("alias.jsonl");
    std::fs::hard_link(&file, &alias).unwrap();
    assert_eq!(
        phone
            .read("sessions.transcript", auth, &json!({"id":id}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    std::fs::remove_file(alias).unwrap();
    for _ in 5..navak_remote::LimitConfig::default().calls_per_window {
        assert_eq!(
            phone
                .read("sessions.list", auth, &json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        phone
            .read("sessions.list", auth, &json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        phone
            .read("sessions.list", &credentials[1], &json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    phone.close().await;
}

#[tokio::test]
async fn phone_uses_the_registered_import_and_rechecks_visibility_before_publication() {
    let (devices, store, credentials) = paired_phones();
    let folder = tempfile::tempdir().unwrap();
    let alternate = folder.path().join("saved-import");
    std::fs::create_dir(&alternate).unwrap();
    let file = alternate.join(format!("{PUBLIC_ID}.jsonl"));
    let project = visible_project();
    let cwd = project.path().display().to_string();
    let secret = "shard-of-complete-fixture-value";
    let raw = format!("{} {secret}", "x".repeat(70));
    let message = json!({"type":"user","sessionId":PUBLIC_ID,"cwd":cwd,
        "message":{"role":"user","content":"registered"}});
    let record = format!("{{\"type\":\"ai-title\",\"aiTitle\":{}}}", json!(raw));
    std::fs::write(&file, format!("{message}\n{record}\n")).unwrap();
    let bytes = std::fs::metadata(&file).unwrap().len();
    let meta = navak_agents::claude::history::read_transcript(&file, (20, bytes)).unwrap();
    let truncated = meta.title.unwrap();
    assert!(
        truncated.ends_with('…') && truncated.contains("shard-of-") && !truncated.contains(secret)
    );
    let id = store
        .call_blocking(move |db| {
            db.import_history(&[navak_store::HistoryRecord {
                agent: AgentKind::Claude,
                agent_session_id: PUBLIC_ID.into(),
                cwd,
                title: truncated,
                created_at: 10,
                last_activity_at: 20,
                transcript_path: file.to_string_lossy().into_owned(),
                transcript_mtime: 20,
                transcript_size: 100,
            }])?;
            Ok(db
                .session_by_agent_id(AgentKind::Claude, PUBLIC_ID)?
                .unwrap()
                .id)
        })
        .unwrap();
    let hidden = store
        .call_blocking({
            let temp_path = folder.path().to_string_lossy().into_owned();
            move |db| {
                Ok(db
                    .create_session(&NewSession {
                        agent: AgentKind::Claude,
                        cwd: temp_path,
                        title: Some("hidden".into()),
                        class: SessionClass::Interactive,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        mcp_profile: None,
                        provider: None,
                    })?
                    .id)
            }
        })
        .unwrap();
    let archive = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let masking = Masking::detached();
    masking.learn(secret);
    let mut source = Source::new(masking, Some(folder.path().to_owned()), None);
    source.before_publish = Some(Arc::new({
        let archive = archive.clone();
        let id = id.clone();
        move || {
            if archive.swap(false, std::sync::atomic::Ordering::SeqCst) {
                let id = id.clone();
                store
                    .call_blocking(move |db| db.archive_session(&id))
                    .unwrap();
            }
        }
    }));
    let phone = Phone::start(devices.with_phone_reads(source)).await;
    let auth = &credentials[0];
    let list = body(
        phone
            .read("sessions.list", auth, &json!({}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(list["sessions"][0]["id"], id.0);
    assert_eq!(list["sessions"][0]["title"], "");
    assert_eq!(
        phone
            .read("sessions.transcript", auth, &json!({"id":hidden}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let history = body(
        phone
            .read("sessions.transcript", auth, &json!({"id":id}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(history["messages"][0]["text"], "registered");
    archive.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        phone
            .read("sessions.transcript", auth, &json!({"id":id}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        body(
            phone
                .read("sessions.list", auth, &json!({}))
                .send()
                .await
                .unwrap()
        )
        .await["sessions"],
        json!([])
    );
    phone.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_read_reserves_capacity_per_device_and_revocation_interrupts_pending_responses() {
    let (devices, _, credentials) = paired_phones();
    let auth = &credentials[0];
    let token = format!(
        "{}{}",
        auth.0.strip_prefix("navak_device=").unwrap(),
        auth.1
    );
    let caller = devices.authenticate_device(&token).unwrap();
    let mut source = Source::new(Masking::detached(), None, None);
    let (entered, mut registered) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    source.before_publish = Some(Arc::new({
        let release = release.clone();
        move || {
            entered.send(()).unwrap();
            let (lock, wake) = &*release;
            let _done = wake
                .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(4), |done| !*done)
                .unwrap();
        }
    }));
    let phone = Phone::start(devices.clone().with_phone_reads(source)).await;
    let mut pending = Vec::new();
    for _ in 0..4 {
        let query = phone.read("sessions.list", auth, &json!({}));
        pending.push(tokio::spawn(query.send()));
        tokio::time::timeout(Duration::from_secs(2), registered.recv())
            .await
            .unwrap()
            .unwrap();
    }
    let probe = phone.session(&auth.0, &auth.1).send().await.unwrap();
    assert_eq!(probe.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(probe.headers().contains_key("retry-after"));
    assert_eq!(
        phone
            .read("sessions.list", auth, &json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    let other = &credentials[1];
    assert_eq!(
        phone
            .session(&other.0, &other.1)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(
        devices
            .revoke(navak_ipc::DeviceRef {
                id: caller.device.as_str().into()
            })
            .await
            .unwrap()
            .revoked
    );
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    for call in pending {
        assert!(call.await.unwrap().is_err());
    }
    assert_eq!(
        phone
            .session(&auth.0, &auth.1)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    phone.close().await;
}

#[tokio::test]
async fn phone_offsets_count_only_visible_sessions_and_never_offer_an_empty_next_page() {
    let (devices, store, credentials) = paired_phones();
    let temp = tempfile::tempdir().unwrap();
    let hidden = temp.path().to_string_lossy().into_owned();
    let project = visible_project();
    let cwd = project.path().display().to_string();
    let expected = store
        .call_blocking(move |db| {
            let mut expected = Vec::new();
            for at in (1..=7).rev() {
                let visible = at % 2 == 0;
                let session = db.create_session(&NewSession {
                    agent: AgentKind::Claude,
                    cwd: if visible { cwd.clone() } else { hidden.clone() },
                    title: Some("old shortened automatic fixture…".into()),
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                    provider: None,
                })?;
                db.touch_session(&session.id, at)?;
                if visible {
                    expected.push(session.id.0);
                }
            }
            Ok(expected)
        })
        .unwrap();
    let phone =
        Phone::start(devices.with_phone_reads(Source::new(Masking::detached(), None, None))).await;
    let auth = &credentials[0];
    for (offset, id) in expected.iter().enumerate() {
        let reply = phone
            .read("sessions.list", auth, &json!({"limit":1,"offset":offset}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let page = body(reply).await;
        let rows = page["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], *id);
        assert_eq!(rows[0]["title"], "");
        assert_eq!(
            page["next_offset"],
            json!((offset + 1 < expected.len()).then_some(offset + 1))
        );
    }
    let page = body(
        phone
            .read("sessions.list", auth, &json!({"limit":3}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(page["sessions"].as_array().unwrap().len(), 3);
    assert_eq!(page["next_offset"], Value::Null);
    phone.close().await;
}

#[tokio::test]
async fn phone_list_stream_reserves_ordinary_reads_and_coalesces_store_changes() {
    let (devices, store, credentials) = paired_phones();
    let (visible, _project) = add_session(&store, AgentKind::Claude, "visible before");
    let devices = devices.with_phone_reads(Source::new(Masking::detached(), None, None));
    let phone = Phone::start(devices.clone()).await;
    let auth = &credentials[0];
    let page = body(
        phone
            .read("sessions.list", auth, &json!({}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let cursor = page["list_cursor"].as_str().unwrap();
    let subscribe = || {
        phone
            .request(Method::POST, "/v1/list/events")
            .header("content-type", "application/json")
            .header("origin", ORIGIN_URL)
            .header("cookie", auth.0.as_str())
            .header("x-navak-device-proof", auth.1.as_str())
            .timeout(Duration::from_secs(15))
            .body(json!({"cursor":cursor}).to_string())
    };
    let mut streams = Vec::new();
    for _ in 0..3 {
        let mut response = subscribe().send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "text/event-stream");
        assert_eq!(
            response.chunk().await.unwrap().unwrap().as_ref(),
            b": ready\n\n"
        );
        streams.push(response);
    }
    let full = subscribe().send().await.unwrap();
    assert_eq!(full.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        phone
            .session(&auth.0, &auth.1)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    // A hidden project's insertion wakes the store revision watcher only.
    let hidden = tempfile::tempdir().unwrap();
    let hidden_path = hidden.path().to_string_lossy().into_owned();
    store
        .call_blocking(move |db| {
            db.create_session(&NewSession {
                agent: AgentKind::Claude,
                cwd: hidden_path,
                title: Some("hidden fixture title".into()),
                class: SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
                provider: None,
            })
        })
        .unwrap();
    let unchanged = body(
        phone
            .read("sessions.list", auth, &json!({}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(unchanged, page);
    assert!(
        tokio::time::timeout(Duration::from_millis(900), streams[0].chunk())
            .await
            .is_err()
    );
    let id = navak_core::model::SessionId(visible);
    store
        .call_blocking(move |db| {
            db.set_custom_title(&id, Some("visible after"))?;
            db.touch_session(&id, 100)?;
            db.touch_session(&id, 200)
        })
        .unwrap();
    for mut stream in streams {
        assert_eq!(
            stream.chunk().await.unwrap().unwrap().as_ref(),
            b"event: list.changed\ndata: {}\n\n"
        );
        assert!(stream.chunk().await.unwrap().is_none());
    }
    // A change before resubscribing with the old cursor is delivered too.
    let resumed = subscribe().send().await.unwrap().bytes().await.unwrap();
    assert_eq!(
        resumed.as_ref(),
        b": ready\n\nevent: list.changed\ndata: {}\n\n"
    );
    let fresh = body(
        phone
            .read("sessions.list", auth, &json!({}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let mut pending = subscribe()
        .body(json!({"cursor": fresh["list_cursor"]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(
        pending.chunk().await.unwrap().unwrap().as_ref(),
        b": ready\n\n"
    );
    let token = format!(
        "{}{}",
        auth.0.strip_prefix("navak_device=").unwrap(),
        auth.1
    );
    let caller = devices.authenticate_device(&token).unwrap();
    devices
        .revoke(navak_ipc::DeviceRef {
            id: caller.device.as_str().into(),
        })
        .await
        .unwrap();
    assert!(pending.chunk().await.is_err());
    assert_eq!(
        subscribe().send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    phone.close().await;
}

#[tokio::test]
async fn a_phone_cannot_receive_queue_text_prepared_before_a_mask_change() {
    use navak_core::model::SessionId;
    let (devices, store, credentials) = paired_phones();
    let (id, _project) = add_session(&store, AgentKind::Codex, "Mask fixture");
    let id = SessionId(id);
    let secret = "sample-phrase-before-mask-change";
    store
        .call_blocking({
            let id = id.clone();
            move |db| db.push_queue_item(&id, &format!("memo {secret}"))
        })
        .unwrap();

    let masking = Masking::detached();
    let mut source = Source::new(masking.clone(), None, None);
    let at_projection = masking.clone();
    source.before_publish = Some(Arc::new(move || at_projection.learn(secret)));
    let devices = devices.with_phone_reads(source);
    let phone = Phone::start(devices.clone()).await;
    let read = || phone.read("queue.list", &credentials[0], &json!({"id": id}));
    let stale = read().send().await.unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(body(stale).await, json!({}));
    // Registering the same value again leaves the mask and the new page current.
    let fresh = read().send().await.unwrap();
    assert_eq!(fresh.status(), StatusCode::OK);
    assert_eq!(body(fresh).await["items"][0]["text"], "memo [redacted]");

    // Rotate the mask after the blocking reader has also rechecked the grant,
    // while the page is still waiting for the HTTP task to publish it.
    let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let _client = std::net::TcpStream::connect(socket.local_addr().unwrap()).unwrap();
    let connection = crate::devices::reads::ReadConnection::new(socket.accept().unwrap().0);
    let request = read().build().unwrap();
    let token = device_credential(request.headers()).unwrap();
    let prepared = devices
        .phone_read(
            crate::devices::reads::Operation::Queue,
            &token,
            &serde_json::to_vec(&json!({"id":id})).unwrap(),
            &connection,
        )
        .unwrap();
    masking.learn("another-test-queue-marker");
    assert!(matches!(
        prepared
            .release(
                Arc::new(tokio::sync::Semaphore::new(1))
                    .try_acquire_owned()
                    .unwrap()
            )
            .await,
        Err(crate::devices::reads::ReadError::Stale)
    ));
    phone.close().await;
}

#[tokio::test]
async fn phone_pending_rechecks_approval_grant_and_masks_before_release() {
    let (devices, store, credentials) = paired_phones();
    let auth = &credentials[0];
    let token = format!(
        "{}{}",
        auth.0.strip_prefix("navak_device=").unwrap(),
        auth.1
    );
    let mut grant = store
        .by_token_hash(navak_remote::TokenHash::of(&token))
        .unwrap()
        .unwrap();
    let masking = Masking::detached();
    let manager = navak_sessions::SessionManager::new(
        store.clone(),
        navak_sessions::ManagerConfig::new(r"C:\nonexistent\fixture.exe"),
    )
    .await
    .unwrap();
    let mut source = Source::new(masking.clone(), None, None);
    let revoke_during_read = Arc::new(std::sync::atomic::AtomicBool::new(false));
    source.before_publish = Some(Arc::new({
        let store = store.clone();
        let id = grant.id.clone();
        let revoke = revoke_during_read.clone();
        move || {
            if revoke.load(std::sync::atomic::Ordering::SeqCst) {
                store.revoke(&id, 1).unwrap();
            } else {
                masking.learn("synthetic-late-mask");
            }
        }
    }));
    let phone = Phone::start(devices.with_phone_sender(manager).with_phone_reads(source)).await;
    let read = || phone.read("phone.pending", auth, &json!({}));
    assert_eq!(read().send().await.unwrap().status(), StatusCode::FORBIDDEN);
    store.delete(&grant.id).unwrap();
    grant.scopes = [Scope::Approve].into_iter().collect();
    store.insert(grant).unwrap();
    let stale = read().send().await.unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(body(stale).await, json!({}));
    assert_eq!(
        body(read().send().await.unwrap()).await,
        json!({"items":[],"next_cursor":null})
    );
    for params in [
        json!({"decision":"allow_once"}),
        json!({"limit":31}),
        json!({"before":"invalid"}),
        json!({"offset":1}),
    ] {
        assert_eq!(
            phone
                .read("phone.pending", auth, &params)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    revoke_during_read.store(true, std::sync::atomic::Ordering::SeqCst);
    let refused = read().send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body(refused).await, json!({}));
    phone.close().await;
}

#[tokio::test]
async fn phone_queue_masks_open_text_and_rechecks_session_and_items_before_publication() {
    use navak_core::model::{Attachment, DeliveryMode, QueueStatus, SessionId};
    use std::sync::atomic::{AtomicU8, Ordering};
    let (devices, store, credentials) = paired_phones();
    let (id, _project) = add_session(&store, AgentKind::Claude, "Queue fixture");
    let id = SessionId(id);
    let secret = "made-up-sensitive-queue-phrase";
    let waiting = store
        .call_blocking({
            let id = id.clone();
            move |db| {
                let mut attachment = Attachment::unreadable();
                attachment.id = "internal-attachment-id".into();
                attachment.name = "hidden-name.txt".into();
                let opened = db.push_queue_item_as(
                    &id,
                    &format!("visible {secret}\nAttached files:\nprivate path"),
                    &[attachment],
                    DeliveryMode::Steer,
                )?;
                db.set_queue_status(opened.id, QueueStatus::Sending)?;
                let waiting = db.push_queue_item(&id, &"я".repeat(4097))?;
                let done = db.push_queue_item(&id, "completed private row")?;
                db.set_queue_status(done.id, QueueStatus::Done)?;
                Ok(waiting.id)
            }
        })
        .unwrap();
    let action = Arc::new(AtomicU8::new(0));
    let masking = Masking::detached();
    masking.learn(secret);
    let mut source = Source::new(masking, None, None);
    source.before_publish = Some(Arc::new({
        let action = action.clone();
        let id = id.clone();
        move || match action.swap(0, Ordering::SeqCst) {
            1 => {
                store
                    .call_blocking(move |db| db.edit_queue_item(waiting, "replacement"))
                    .unwrap();
            }
            2 => {
                let id = id.clone();
                store
                    .call_blocking(move |db| db.delete_session(&id))
                    .unwrap();
            }
            _ => {}
        }
    }));
    let phone = Phone::start(devices.with_phone_reads(source)).await;
    let auth = &credentials[0];
    let read = || phone.read("queue.list", auth, &json!({"id":id}));
    let reply = read().send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(
        body(reply).await,
        json!({"more":false,"items":[
            {"status":"sending","delivery":"steer","text":"visible [redacted]"},
            {"status":"queued","delivery":"after_turn","text":null}
        ]})
    );
    for query in [
        json!({"id":PUBLIC_ID.to_uppercase()}),
        json!({"id":"not-a-session"}),
        json!({"id":id,"offset":1}),
    ] {
        assert_eq!(
            phone
                .read("queue.list", auth, &query)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    action.store(1, Ordering::SeqCst);
    let edited = read().send().await.unwrap();
    assert_eq!(edited.status(), StatusCode::CONFLICT);
    assert_eq!(body(edited).await, json!({}));
    action.store(2, Ordering::SeqCst);
    let gone = read().send().await.unwrap();
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(gone).await, json!({}));
    phone.close().await;
}

mod outgoing;
mod tool_result;
