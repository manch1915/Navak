//! One owner-scoped, memory-only draft. Button records contain no audio or transcript.

use super::*;
use crate::{MAX_DOWNLOAD_BYTES, VoiceChoice, VoiceMeta};

#[derive(Clone)]
pub(super) struct Draft {
    pub(super) session: String,
    pub(super) expires: Instant,
    id: i64,
    owner: Owner,
    epoch: u64,
    text: String,
    editing_message: Option<i64>,
}

impl Draft {
    fn current(&self, access: &SharedAccess, state: &dyn StatePort, epoch: u64) -> bool {
        access.lock().unwrap_or_else(|e| e.into_inner()).owner() == Some(self.owner)
            && epoch == self.epoch
            && Instant::now() < self.expires
            && state.load_owner().ok().flatten() == Some(self.owner)
            && state.selected_session(self.owner).ok().flatten().as_ref() == Some(&self.session)
    }
}

impl<E: EnginePort, B: ButtonStore<ButtonAction> + Send> Worker<E, B> {
    fn voice_current(&self, draft: &Draft) -> bool {
        draft.current(
            &self.access,
            self.state.as_ref(),
            *self.voice_epoch.borrow(),
        )
    }
    fn preview_text(&self, input: &str) -> Option<String> {
        let shown = self.filter.filter(input.trim());
        // One complete preview with room for a title, translated instructions and buttons.
        (!shown.trim().is_empty() && crate::utf16_len(&shown) <= 3000).then_some(shown)
    }

    pub(super) fn discard_voice(&mut self) {
        self.voice_jobs.abort_all();
        let Some(draft) = self.voice.take() else {
            return;
        };
        if let Some(message) = draft.editing_message
            && Instant::now() < draft.expires
        {
            let _ = self.state.voice_edit_prompt(draft.owner, message, None);
        }
        if let Some(key) = self
            .prompts
            .iter()
            .find(|p| p.prompt == Some(PromptRef::Voice(draft.id)))
            .and_then(|p| p.keys.first())
            .copied()
        {
            self.close_prompt_with_key(&key, self.texts().marked_expired());
        }
    }

    pub(super) fn voice_note(&mut self, owner: Owner, id: i64, date: i64, meta: VoiceMeta) {
        let Some(recognizer) = self.recognizer.clone() else {
            return;
        };
        let Ok(Some(session)) = self.state.selected_session(owner) else {
            self.say(
                owner.chat_id,
                self.texts().need_session().into(),
                true,
                None,
            );
            return;
        };
        let mut revoked = self.voice_epoch.clone();
        let draft = Draft {
            id,
            owner,
            session,
            epoch: *revoked.borrow_and_update(),
            text: String::new(),
            editing_message: None,
            expires: Instant::now() + self.button_ttl,
        };
        if !self.voice_current(&draft) {
            return;
        }
        self.discard_voice();
        self.voice = Some(draft.clone());
        let (api, access, state, filter) = (
            self.api.clone(),
            self.access.clone(),
            self.state.clone(),
            self.filter.clone(),
        );
        self.voice_jobs.spawn(async move {
            let scope = revoked.clone();
            let current = || draft.current(&access, state.as_ref(), *scope.borrow());
            let recognize = async {
                if meta.file_size.is_some_and(|n| n > MAX_DOWNLOAD_BYTES)
                    || !recognizer.available(date).await
                    || !current()
                {
                    return None;
                }
                let file = api.get_file(&meta.file_id).await.ok()?;
                if file.file_id != meta.file_id || !recognizer.available(date).await || !current() {
                    return None;
                }
                let audio = api.download_file(&file, MAX_DOWNLOAD_BYTES).await.ok()?;
                if !audio.starts_with(b"OggS") || !recognizer.available(date).await || !current() {
                    return None;
                }
                let transcript = recognizer.transcribe(audio).await.ok()?;
                Some(filter.filter(transcript.trim()))
            };
            let result = tokio::select! {
                biased;
                _ = revoked.changed() => None,
                _ = tokio::time::sleep_until(draft.expires) => None,
                text = recognize => text,
            };
            (id, result)
        });
    }

    pub(super) fn voice_recognized(&mut self, id: i64, text: Option<String>) {
        if self.voice.as_ref().is_none_or(|d| d.id != id) {
            return;
        }
        let Some(mut draft) = self.voice.take() else {
            return;
        };
        if !self.voice_current(&draft) {
            return;
        }
        if let Some(text) = text.and_then(|s| self.preview_text(&s)) {
            draft.text = text;
            self.show_voice(draft);
        } else {
            self.say(
                draft.owner.chat_id,
                self.texts().voice_failed().into(),
                true,
                None,
            );
        }
    }

    fn show_voice(&mut self, draft: Draft) {
        let t = self.texts();
        let text = format!(
            "{} «{}»\n{}",
            t.voice_preview(),
            self.name_of(&draft.session),
            draft.text
        );
        let buttons = [
            (t.send(), VoiceChoice::Send),
            (t.voice_edit(), VoiceChoice::Edit),
            (t.voice_cancel(), VoiceChoice::Cancel),
        ]
        .into_iter()
        .map(|(label, choice)| PlannedButton {
            label: label.into(),
            action: ButtonAction::Voice {
                voice_id: draft.id,
                choice,
            },
        })
        .collect();
        // An ordinary reply to this preview must never fall through to a session, including
        // after a restart. Only the live edit state below may consume an explicit reply.
        self.open_prompt(
            draft.owner.chat_id,
            text,
            vec![buttons],
            Some(PromptRef::Voice(draft.id)),
            false,
            None,
        );
        self.voice = Some(draft);
    }

    pub(super) fn voice_edit(&mut self, owner: Owner, reply: Option<i64>, input: &str) -> bool {
        let Some(editing) = self.voice.as_ref().and_then(|d| d.editing_message) else {
            return false;
        };
        if reply.is_some_and(|id| id != editing) {
            return false;
        }
        let Some(mut draft) = self.voice.take() else {
            return true;
        };
        if draft.owner != owner || !self.voice_current(&draft) {
            return true;
        }
        let t = self.texts();
        if reply != Some(editing) {
            self.voice = Some(draft);
            self.say(owner.chat_id, t.voice_reply().into(), true, None);
        } else if let Some(shown) = self.preview_text(input)
            && self
                .state
                .voice_edit_prompt(owner, editing, None)
                .unwrap_or(false)
        {
            draft.text = shown;
            draft.editing_message = None;
            self.show_voice(draft);
        } else {
            self.voice = Some(draft);
            self.say(owner.chat_id, t.voice_failed().into(), true, None);
        }
        true
    }

    pub(super) async fn voice_press(
        &mut self,
        via: Via,
        message: i64,
        key: ButtonKey,
        query: String,
        id: i64,
        choice: VoiceChoice,
    ) {
        let t = self.texts();
        let authorized = self.voice.as_ref().is_some_and(|d| {
            d.id == id
                && d.owner.user_id == via.telegram_user_id
                && d.owner.chat_id == via.telegram_user_id
                && d.editing_message.is_none()
                && self.voice_current(d)
        }) && self
            .prompts
            .iter()
            .any(|p| p.prompt == Some(PromptRef::Voice(id)) && p.keys.contains(&key));
        if !authorized {
            self.answer(query, t.expired());
            self.close_prompt_with_key(&key, t.marked_expired());
            return;
        }
        let Some(mut draft) = self.voice.take() else {
            return;
        };
        let marker = match choice {
            VoiceChoice::Cancel => t.voice_cancelled(),
            VoiceChoice::Edit => {
                let remaining = draft.expires.saturating_duration_since(Instant::now());
                if self
                    .state
                    .voice_edit_prompt(draft.owner, message, Some(remaining))
                    .unwrap_or(false)
                {
                    draft.editing_message = Some(message);
                    self.voice = Some(draft);
                    t.voice_reply()
                } else {
                    t.refused()
                }
            }
            VoiceChoice::Send => {
                if self.filter.filter(&draft.text) != draft.text {
                    t.refused()
                } else {
                    match tokio::time::timeout(
                        self.engine_timeout,
                        self.engine
                            .send_to_session(&draft.session, &draft.text, via),
                    )
                    .await
                    {
                        Ok(Ok(Delivered::Accepted)) => t.applied(),
                        Ok(Ok(Delivered::NoSuchSession)) => t.no_such_session(),
                        _ => t.unknown_outcome(),
                    }
                }
            }
        };
        self.answer(query, marker);
        self.close_prompt_with_key(&key, marker);
    }
}
