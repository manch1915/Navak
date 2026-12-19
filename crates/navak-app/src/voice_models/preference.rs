//! The model ID in `window/voice-model.json`. Only catalog entries can become selections.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use gpui_kit::Context;
use navak_voice::{MODELS, ModelSpec};
use tokio::sync::watch;

use crate::settings_view::SettingsView;

#[derive(Clone, Copy)]
enum Choice {
    Unread,
    Loading,
    Saved(usize),
    User(usize, &'static str),
}

impl Choice {
    fn restore(&mut self, index: usize) -> bool {
        if !matches!(self, Self::Loading) {
            return false;
        }
        *self = Self::Saved(index);
        true
    }
}

pub(super) struct Preference {
    path: Option<PathBuf>,
    current: watch::Sender<Choice>,
    // Writers serialize file replacements. Selecting on the UI thread only updates the sender.
    writer: Arc<Mutex<watch::Receiver<Choice>>>,
}

/// Read-only preference used by every composer in this window.
#[derive(Clone)]
pub(crate) struct SelectedModel {
    current: watch::Receiver<Choice>,
    catalog: [ModelSpec; MODELS.len()],
}

impl SelectedModel {
    #[cfg(test)]
    pub(crate) fn for_test(model: navak_ipc::DictationModel) -> Self {
        let index = MODELS
            .iter()
            .position(|spec| spec.id == model.id())
            .unwrap();
        Self {
            current: watch::channel(Choice::Saved(index)).1,
            catalog: MODELS,
        }
    }
    pub(crate) fn get(&self) -> Option<navak_ipc::DictationModel> {
        use navak_ipc::DictationModel::{Base, Small};
        let index = match *self.current.borrow() {
            Choice::Unread | Choice::Loading => return None,
            Choice::Saved(i) | Choice::User(i, _) => i,
        };
        [Base, Small]
            .into_iter()
            .find(|m| m.id() == self.catalog[index].id)
    }
}

impl Preference {
    pub(super) fn selection(&self, catalog: [ModelSpec; MODELS.len()]) -> SelectedModel {
        SelectedModel {
            current: self.current.subscribe(),
            catalog,
        }
    }

    pub(super) fn new(data: Option<&Path>) -> Self {
        let initial = if data.is_some() {
            Choice::Unread
        } else {
            Choice::Saved(0)
        };
        let (current, receiver) = watch::channel(initial);
        Self {
            path: data.map(|d| d.join("window").join("voice-model.json")),
            current,
            writer: Arc::new(Mutex::new(receiver)),
        }
    }

    pub(super) fn index(&self) -> Option<usize> {
        match *self.current.borrow() {
            Choice::Unread | Choice::Loading => None,
            Choice::Saved(index) | Choice::User(index, _) => Some(index),
        }
    }

    pub(super) fn restore(
        &self,
        catalog: [ModelSpec; MODELS.len()],
        cx: &mut Context<SettingsView>,
    ) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        if !matches!(*self.current.borrow(), Choice::Unread) {
            return;
        }
        self.current.send_replace(Choice::Loading);
        let path = path.clone();
        let read = cx
            .background_executor()
            .spawn(async move { read_index(&path, &catalog) });
        let current = self.current.clone();
        cx.spawn(async move |view, cx| {
            let index = read.await.unwrap_or(0);
            if current.send_if_modified(|choice| choice.restore(index)) {
                let _ = view.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }

    pub(super) fn choose(&self, index: usize, model: ModelSpec, cx: &mut Context<SettingsView>) {
        self.current.send_replace(Choice::User(index, model.id));
        if let Some(path) = self.path.clone() {
            let writer = Arc::clone(&self.writer);
            cx.background_executor()
                .spawn(async move { flush(&path, &writer) })
                .detach();
        }
    }
}

impl Drop for Preference {
    fn drop(&mut self) {
        // The process may exit before its executor gets another turn after the window closes.
        if let Some(path) = &self.path {
            flush(path, &self.writer);
        }
    }
}

fn read_index(path: &Path, catalog: &[ModelSpec]) -> Option<usize> {
    let file = File::open(path).ok()?;
    let bytes = crate::composer::upload::read_limited(file, 256)?;
    let id: String = serde_json::from_slice(&bytes).ok()?;
    catalog.iter().position(|model| model.id == id)
}

fn flush(path: &Path, writer: &Mutex<watch::Receiver<Choice>>) {
    let mut receiver = writer.lock().unwrap_or_else(PoisonError::into_inner);
    if !receiver.has_changed().unwrap_or(false) {
        return;
    }
    let choice = *receiver.borrow_and_update();
    if let Choice::User(_, id) = choice {
        let result = serde_json::to_vec(id)
            .map_err(std::io::Error::from)
            .and_then(|bytes| crate::composer::store::write(path, &bytes));
        if let Err(error) = result {
            receiver.mark_changed();
            tracing::warn!(%error, "cannot save the voice model preference");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_invalid_or_oversized_preferences_use_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice-model.json");
        assert_eq!(read_index(&path, &MODELS), None);
        let mut oversized = br#""small-q5_1""#.to_vec();
        oversized.resize(257, b' ');
        for bytes in [
            br#""../small-q5_1""#.as_slice(),
            b"1",
            b"not json",
            &oversized,
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(read_index(&path, &MODELS), None);
        }
        std::fs::write(&path, br#""small-q5_1""#).unwrap();
        assert_eq!(read_index(&path, &MODELS), Some(1));
        assert_eq!(read_index(&path, &[MODELS[1], MODELS[0]]), Some(0));
    }

    #[test]
    fn an_earlier_disk_read_cannot_override_a_user_selection() {
        let mut choice = Choice::User(1, MODELS[1].id);
        assert!(!choice.restore(0));
        assert!(matches!(choice, Choice::User(1, _)));
    }

    #[test]
    fn the_composer_observes_restored_and_new_choices_without_inspecting_models() {
        use navak_ipc::DictationModel::{Base, Small};
        let dir = tempfile::tempdir().unwrap();
        let pref = Preference::new(Some(dir.path()));
        let reader = pref.selection(MODELS);
        assert_eq!(reader.get(), None);
        pref.current.send_replace(Choice::Loading);
        assert_eq!(reader.get(), None);
        pref.current.send_if_modified(|choice| choice.restore(1));
        assert_eq!(reader.get(), Some(Small));
        pref.current.send_replace(Choice::User(0, Base.id()));
        assert_eq!(reader.get(), Some(Base));
        assert!(!dir.path().join("models").exists());
    }

    #[test]
    fn inspection_finishing_before_the_saved_choice_cannot_enable_the_wrong_download() {
        use super::super::{State, VoiceModels};
        let dir = tempfile::tempdir().unwrap();
        let (mut models, _) = VoiceModels::fixture(Some(dir.path().into()));
        for slot in &mut models.slots {
            slot.state = watch::channel(State::Missing).1;
        }
        assert!(models.action_target().is_none());
        models.preference.current.send_replace(Choice::Loading);
        assert!(models.action_target().is_none());
        assert!(
            models
                .preference
                .current
                .send_if_modified(|choice| choice.restore(1))
        );
        assert_eq!(models.action_target(), Some((1, State::Missing)));
    }
}
