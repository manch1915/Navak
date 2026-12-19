//! The private Telegram chat's consent to one provider account, URL and speech model.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use navak_core::provider::Compat;
use navak_ipc::{RpcError, TelegramVoiceRoute};
use navak_providers::{BoundKey, Endpoint};
use navak_telegram::{EngineError, VoiceRecognizer};
use serde::{Deserialize, Serialize};

use super::{Providers, ops};
use crate::handler::store_error;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Consent {
    route: TelegramVoiceRoute,
    /// Telegram timestamp on the bot's message marking the new destination in this chat.
    telegram_since: i64,
    grant: String,
}

struct Speech {
    providers: Providers,
    bot: i64,
    user: i64,
    consent: Consent,
}

fn changed() -> RpcError {
    RpcError::conflict("speech provider, account or private chat changed")
}

impl Providers {
    async fn speech_key(
        &self,
        route: &TelegramVoiceRoute,
    ) -> Result<(Endpoint, BoundKey), RpcError> {
        let spec = self.spec(&route.provider).await?;
        if spec.compat != Compat::OpenAiResponses
            || spec.revision != route.revision
            || spec.base_url != route.base_url
            || !navak_providers::valid_model_id(&route.model)
        {
            return Err(changed());
        }
        let endpoint = ops::endpoint_of(&spec).map_err(|_| changed())?;
        if !(endpoint.base_url().is_https() || endpoint.base_url().is_loopback()) {
            return Err(changed());
        }
        let keys = self.0.keys.clone();
        let origin = endpoint.origin().clone();
        let id = spec.id;
        let record = tokio::task::spawn_blocking(move || keys.get_versioned(id.as_str(), &origin))
            .await
            .map_err(|_| changed())?;
        match record {
            Ok(Some((key, revision))) if route.key_version == format!("{revision:016x}") => {
                Ok((endpoint, key))
            }
            _ => {
                self.cache().keys.remove(&route.provider);
                Err(changed())
            }
        }
    }

    async fn saved_voice(&self) -> Result<Option<(i64, i64, Consent)>, RpcError> {
        let row = self
            .0
            .store
            .call(|db| db.telegram_voice_consent())
            .await
            .map_err(store_error)?;
        Ok(row.and_then(|(bot, user, raw)| {
            serde_json::from_str(&raw)
                .ok()
                .map(|grant| (bot, user, grant))
        }))
    }

    pub(crate) async fn voice_route(
        &self,
        user: i64,
    ) -> Result<Option<TelegramVoiceRoute>, RpcError> {
        let Some((_, linked, consent)) = self.saved_voice().await? else {
            return Ok(None);
        };
        if linked != user {
            return Ok(None);
        }
        let current = self.speech_key(&consent.route).await.is_ok();
        Ok(current.then_some(consent.route))
    }

    pub(crate) async fn configure_voice(
        &self,
        user: i64,
        link_id: String,
        route: Option<TelegramVoiceRoute>,
        confirmation: impl Future<Output = Result<i64, RpcError>>,
    ) -> Result<(), RpcError> {
        let Some(route) = route else {
            return self.set_voice(user, link_id, None).await;
        };
        {
            let _guard = self.0.launches.write().await;
            self.speech_key(&route).await?;
            // Telegram may deliver the notice even if its receipt is lost. From this
            // point a new recording can never fall back to the previous destination.
            self.write_voice_consent(user, link_id.clone(), None)
                .await?;
        }
        let since = confirmation.await?;
        self.set_voice(user, link_id, Some((route, since))).await
    }

    async fn set_voice(
        &self,
        user: i64,
        link_id: String,
        destination: Option<(TelegramVoiceRoute, i64)>,
    ) -> Result<(), RpcError> {
        let _guard = self.0.launches.write().await;
        let raw = if let Some((route, telegram_since)) = destination {
            if telegram_since <= 0 {
                return Err(changed());
            }
            self.speech_key(&route).await?;
            let consent = Consent {
                route,
                telegram_since,
                grant: uuid::Uuid::new_v4().to_string(),
            };
            Some(serde_json::to_string(&consent).map_err(|_| changed())?)
        } else {
            None
        };
        self.write_voice_consent(user, link_id, raw).await
    }

    async fn write_voice_consent(
        &self,
        user: i64,
        link_id: String,
        raw: Option<String>,
    ) -> Result<(), RpcError> {
        let saved = self
            .0
            .store
            .call(move |db| db.set_telegram_voice_consent(user, &link_id, raw.as_deref()))
            .await
            .map_err(store_error)?;
        if !saved {
            return Err(changed());
        }
        for (_, active) in self.cache().speech_requests.drain() {
            active.cancel();
        }
        Ok(())
    }

    pub(crate) async fn speech_for_bot(&self, bot: i64) -> Option<Arc<dyn VoiceRecognizer>> {
        let (linked_bot, user, consent) = self.saved_voice().await.ok()??;
        (linked_bot == bot).then(|| {
            Arc::new(Speech {
                providers: self.clone(),
                bot,
                user,
                consent,
            }) as _
        })
    }
}

impl Speech {
    async fn checked_key(&self) -> Result<(Endpoint, BoundKey), EngineError> {
        let refused = || EngineError::new("speech consent is no longer current");
        let saved = self.providers.saved_voice().await.map_err(|_| refused())?;
        if !saved.as_ref().is_some_and(|(bot, user, consent)| {
            *bot == self.bot && *user == self.user && *consent == self.consent
        }) {
            return Err(refused());
        }
        self.providers
            .speech_key(&self.consent.route)
            .await
            .map_err(|_| refused())
    }
}

impl VoiceRecognizer for Speech {
    fn available(&self, message_date: i64) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(async move {
            message_date > self.consent.telegram_since && self.checked_key().await.is_ok()
        })
    }

    fn transcribe(
        &self,
        audio: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Result<String, EngineError>> + Send + '_>> {
        Box::pin(async move {
            let (endpoint, key, active) = {
                let _guard = self.providers.0.launches.read().await;
                let (endpoint, key) = self.checked_key().await?;
                let active = self
                    .providers
                    .cache()
                    .speech_requests
                    .entry(self.consent.route.provider.clone())
                    .or_default()
                    .clone();
                (endpoint, key, active)
            };
            let client = self
                .providers
                .net()
                .map_err(|_| EngineError::new("speech provider unavailable"))?;
            tokio::select! {
                biased;
                () = active.cancelled() => Err(EngineError::new("speech consent revoked")),
                result = client.transcribe_ogg(&endpoint, &key, &self.consent.route.model, audio) => {
                    let transcript = result.map_err(|_| EngineError::new("speech recognition failed"))?;
                    self.checked_key().await?;
                    Ok(transcript)
                }
            }
        })
    }
}

#[cfg(test)]
mod tests;
