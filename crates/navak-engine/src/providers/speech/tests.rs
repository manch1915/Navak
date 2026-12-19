use super::*;
use crate::agent_cli::AgentCli;
use crate::secrets::Masking;
use navak_core::provider::ProviderSpec;
use navak_providers::{ProviderKeys, Secret};
use navak_sessions::{ManagerConfig, SessionManager};

const USER: i64 = 2;
const BOT: i64 = 1;

struct Fixture {
    providers: Providers,
    link: String,
    key_targets: Vec<String>,
    _folder: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let store = navak_store::Store::open(folder.path().join("voice.db")).unwrap();
        let link = store
            .call(|db| {
                db.verify_telegram_bot(BOT)?;
                db.set_telegram_owner(BOT, USER, USER)?;
                db.telegram_voice_link(USER)
            })
            .await
            .unwrap()
            .unwrap();
        let exe = folder.path().join("absent.exe");
        let manager = SessionManager::new(store.clone(), ManagerConfig::new(&exe))
            .await
            .unwrap();
        let providers = Providers::new(
            navak_core::paths::Paths::under(folder.path()),
            store,
            manager,
            navak_ipc::EventBus::new(),
            ProviderKeys::with_prefix(format!("NavakTest/voice-{}/", uuid::Uuid::new_v4())),
            Arc::new(AgentCli::locate(Some(&exe))),
            Arc::new(AgentCli::locate_codex(Some(&exe))),
            None,
            Masking::detached(),
        );
        Self {
            providers,
            link,
            key_targets: Vec::new(),
            _folder: folder,
        }
    }

    async fn route(&mut self, id: &str, url: &str) -> TelegramVoiceRoute {
        let spec: ProviderSpec = serde_json::from_value(serde_json::json!({
            "id":id, "name":id, "compat":"openai_responses", "base_url":url,
            "main_model":"other", "revision":0, "created_at":0, "updated_at":0
        }))
        .unwrap();
        let saved = self
            .providers
            .0
            .store
            .call(move |db| db.save_provider(&spec, None, 1).map(|(s, _)| s))
            .await
            .unwrap();
        self.key_targets
            .push(self.providers.0.keys.target(id).unwrap());
        let key_version = self.write_key(&saved, "fixture-audio-key");
        TelegramVoiceRoute {
            provider: saved.id,
            revision: saved.revision,
            base_url: saved.base_url,
            key_version,
            model: "speech".into(),
        }
    }

    fn write_key(&self, spec: &ProviderSpec, value: &str) -> String {
        let keys = &self.providers.0.keys;
        let id = spec.id.as_str();
        let key = BoundKey::entered_for(
            &ops::endpoint_of(spec).unwrap(),
            Secret::from(value.to_owned()),
        )
        .unwrap();
        keys.set(id, &key).unwrap();
        let (_, version) = keys.stored_origin_version(id).unwrap().unwrap();
        format!("{version:016x}")
    }

    async fn enable(&self, route: &TelegramVoiceRoute, date: i64) -> Result<(), RpcError> {
        self.providers
            .configure_voice(USER, self.link.clone(), Some(route.clone()), async {
                Ok(date)
            })
            .await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for target in &self.key_targets {
            let _ = navak_win::credential::delete(target);
        }
    }
}

#[tokio::test]
async fn voice_consent_is_bound_to_one_link_one_address_and_one_key_revision() {
    let mut fixture = Fixture::new().await;
    let mut route = fixture.route("p-speech", "http://127.0.0.1:1/v1").await;
    let providers = &fixture.providers;
    // A note from a minute before the marker looks new on a PC two minutes behind Telegram.
    let date = ops::now_ms().div_euclid(1000) + 120;
    assert!(providers.speech_for_bot(BOT).await.is_none());
    let mut wrong = route.clone();
    wrong.base_url.push_str("/other");
    assert!(fixture.enable(&wrong, date).await.is_err());
    assert!(
        providers
            .set_voice(3, fixture.link.clone(), Some((route.clone(), date)))
            .await
            .is_err()
    );
    fixture.enable(&route, date).await.unwrap();
    let first = providers.speech_for_bot(BOT).await.unwrap();
    assert!(!first.available(date - 60).await);
    assert!(!first.available(date).await);
    assert!(first.available(date + 1).await);
    assert!(providers.speech_for_bot(9).await.is_none());

    let spec = providers.spec(&route.provider).await.unwrap();
    let fresh = fixture.write_key(&spec, "fixture-rotated-key");
    assert!(!first.available(date + 1).await);
    assert!(providers.voice_route(USER).await.unwrap().is_none());
    assert!(fixture.enable(&route, date + 10).await.is_err());
    route.key_version = fresh;
    fixture.enable(&route, date + 10).await.unwrap();
    let current = providers.speech_for_bot(BOT).await.unwrap();
    assert!(current.available(date + 11).await);
    assert!(!first.available(date + 11).await);

    let fresh_link = providers
        .0
        .store
        .call(|db| {
            db.clear_telegram_owner(BOT)?;
            db.set_telegram_owner(BOT, USER, USER)?;
            db.telegram_voice_link(USER)
        })
        .await
        .unwrap()
        .unwrap();
    assert!(!current.available(date + 11).await);
    assert!(fixture.enable(&route, date + 20).await.is_err());
    assert!(
        providers
            .set_voice(USER, fixture.link.clone(), None)
            .await
            .is_err()
    );
    assert!(providers.voice_route(USER).await.unwrap().is_none());
    providers
        .configure_voice(USER, fresh_link, Some(route), async { Ok(date + 20) })
        .await
        .unwrap();
}

#[tokio::test]
async fn voice_consent_lost_receipt_keeps_both_destinations_disabled() {
    let mut fixture = Fixture::new().await;
    let original = fixture.route("p-first", "http://127.0.0.1:1/v1").await;
    let replacement = fixture.route("p-second", "http://127.0.0.1:2/v1").await;
    fixture.enable(&original, 100).await.unwrap();
    let providers = &fixture.providers;
    let active = providers.speech_for_bot(BOT).await.unwrap();
    let receipt_lost = async {
        assert!(!active.available(201).await);
        assert!(active.transcribe(b"OggS-fixture".to_vec()).await.is_err());
        assert!(providers.speech_for_bot(BOT).await.is_none());
        Err(RpcError::conflict("receipt lost"))
    };
    assert!(
        providers
            .configure_voice(
                USER,
                fixture.link.clone(),
                Some(replacement.clone()),
                receipt_lost
            )
            .await
            .is_err()
    );
    assert!(providers.speech_for_bot(BOT).await.is_none());
    fixture.enable(&replacement, 300).await.unwrap();
    let switched = providers.speech_for_bot(BOT).await.unwrap();
    assert!(!switched.available(201).await);
    assert!(switched.available(301).await);
    assert_eq!(
        providers.voice_route(USER).await.unwrap(),
        Some(replacement)
    );
}

#[tokio::test]
async fn voice_consent_revocation_cancels_a_slow_request() {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut fixture = Fixture::new().await;
    let route = fixture.route("p-slow", &url).await;
    fixture.enable(&route, 100).await.unwrap();
    let speech = fixture.providers.speech_for_bot(BOT).await.unwrap();
    let request = tokio::spawn(async move { speech.transcribe(b"OggS-fixture".to_vec()).await });
    let deadline = std::time::Duration::from_secs(3);
    let (_connection, _) = tokio::time::timeout(deadline, listener.accept())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(deadline, fixture.providers.clear_key(route.provider))
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(deadline, request)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
}
