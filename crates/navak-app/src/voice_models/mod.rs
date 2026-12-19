//! Explicit downloads of recognition models and the optional speech detector.

mod download;
mod preference;
mod strings;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::{IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Toggled,
};
use navak_voice::{MODELS, ModelSpec, SILERO};
use tokio::sync::watch;

use crate::settings_view::SettingsView;
use crate::settings_view::section::{SectionCx, row, segment, segments};
use crate::theme::px_rems;
use download::{Official, Transport};
pub(crate) use preference::SelectedModel;
pub(crate) use strings::{EN, Labels, RU};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Failure {
    Cancelled,
    Network,
    Disk,
    Integrity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Checking,
    Missing,
    Installed,
    Downloading(u64),
    Cancelling,
    Failed(Failure),
}

struct Slot {
    state: watch::Receiver<State>,
    cancel: Option<watch::Sender<()>>,
}

#[derive(Clone, Copy)]
enum Job {
    Inspect,
    Download,
}

const DETECTOR_SLOT: usize = MODELS.len();
pub(crate) const MODEL_DOWNLOAD: usize = MODELS.len();
const DETECTOR_DOWNLOAD: usize = MODEL_DOWNLOAD + 1;

fn display_name(spec: ModelSpec) -> &'static str {
    match spec.id {
        "base-q5_1" => "Base Q5",
        "small-q5_1" => "Small Q5",
        id => id,
    }
}

/// Keyboard slots for the recognizer choices and the two independent download buttons.
pub(crate) const OPTION_COUNT: usize = DETECTOR_DOWNLOAD + 1;

pub(crate) struct VoiceModels {
    preference: preference::Preference,
    slots: [Slot; MODELS.len() + 1],
    data: Option<PathBuf>,
    transport: Arc<dyn Transport>,
    catalog: [ModelSpec; MODELS.len()],
    detector: ModelSpec,
}

impl Default for VoiceModels {
    fn default() -> Self {
        let data = navak_core::paths::Paths::from_env()
            .ok()
            .map(|paths| paths.data_dir().to_owned());
        Self::new(data, MODELS, Arc::new(Official))
    }
}

impl VoiceModels {
    pub(crate) fn selection(&self, cx: &mut Context<SettingsView>) -> SelectedModel {
        self.preference.restore(self.catalog, cx);
        self.preference.selection(self.catalog)
    }

    fn new(
        data: Option<PathBuf>,
        catalog: [ModelSpec; MODELS.len()],
        transport: Arc<dyn Transport>,
    ) -> Self {
        Self {
            preference: preference::Preference::new(data.as_deref()),
            slots: std::array::from_fn(|_| Slot {
                state: watch::channel(State::Checking).1,
                cancel: None,
            }),
            data,
            transport,
            catalog,
            detector: SILERO,
        }
    }

    fn state(&self, index: usize) -> State {
        let slot = &self.slots[index];
        let state = *slot.state.borrow();
        if matches!(state, State::Downloading(_)) && slot.cancel.is_none() {
            State::Cancelling
        } else {
            state
        }
    }

    fn action_target(&self) -> Option<(usize, State)> {
        // Inspection can finish while the saved choice is still being read.
        self.available(self.preference.index()?)
    }

    fn available(&self, index: usize) -> Option<(usize, State)> {
        self.data.as_ref()?;
        let state = self.state(index);
        matches!(
            state,
            State::Downloading(_) | State::Missing | State::Failed(_)
        )
        .then_some((index, state))
    }

    fn resource(&self, index: usize) -> ModelSpec {
        if index == DETECTOR_SLOT {
            self.detector
        } else {
            self.catalog[index]
        }
    }

    pub(crate) fn shown(&mut self, cx: &mut Context<SettingsView>) {
        self.preference.restore(self.catalog, cx);
        for index in 0..self.slots.len() {
            // The worker keeps its sender until it has finished. Rapid navigation
            // must not start another disk scan or disturb a running download.
            if self.slots[index].state.is_closed() {
                self.start(index, Job::Inspect, cx);
            }
        }
    }

    pub(crate) fn activate(&mut self, option: usize, cx: &mut Context<SettingsView>) {
        if let Some(model) = self.catalog.get(option) {
            self.preference.choose(option, *model, cx);
            return;
        }
        let target = match option {
            MODEL_DOWNLOAD => self.action_target(),
            DETECTOR_DOWNLOAD => self.available(DETECTOR_SLOT),
            _ => return,
        };
        match target {
            Some((selected, State::Missing | State::Failed(_))) => {
                self.start(selected, Job::Download, cx)
            }
            Some((selected, State::Downloading(_))) => {
                if let Some(cancel) = self.slots[selected].cancel.take() {
                    cancel.send_replace(());
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, index: usize, job: Job, cx: &mut Context<SettingsView>) {
        let initial = match job {
            Job::Download => State::Downloading(0),
            Job::Inspect => State::Checking,
        };
        let (tx, mut updates) = watch::channel(initial);
        let (cancel, cancelled) = watch::channel(());
        self.slots[index] = Slot {
            state: updates.clone(),
            cancel: matches!(job, Job::Download).then_some(cancel),
        };
        let data = self.data.clone();
        let transport = Arc::clone(&self.transport);
        let spec = self.resource(index);
        cx.background_executor()
            .spawn(async move {
                let result = match (job, data) {
                    (_, None) => Err(Failure::Disk),
                    (Job::Download, Some(data)) => {
                        download::install(&data, spec, &*transport, &tx, cancelled)
                    }
                    (Job::Inspect, Some(data)) => download::inspect(&data, spec),
                };
                tx.send_replace(result.unwrap_or_else(State::Failed));
            })
            .detach();
        cx.spawn(async move |view, cx| {
            while updates.changed().await.is_ok() {
                if view.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn render(&self, scx: &SectionCx, cx: &mut Context<SettingsView>) -> AnyElement {
        let t = scx.tokens;
        let s = &scx.strings.settings.voice_models;
        let selected = self.preference.index();
        let choose = segments(t)
            .id("settings-voice-models")
            .role(Role::RadioGroup)
            .aria_label(s.title)
            .children(self.catalog.iter().enumerate().map(|(index, spec)| {
                let name = display_name(*spec);
                let chosen = Some(index) == selected;
                segment(t, spec.id, name, None, chosen, scx.focused(index))
                    .role(Role::RadioButton)
                    .aria_label(name)
                    .aria_toggled(if chosen {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .when(scx.focused(index), |b| b.aria_active_descendant())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.activate_option(index, window, cx)
                    }))
                    .test_support()
            }))
            .test_support();
        let (hint, action) =
            self.download_control(selected, MODEL_DOWNLOAD, "settings-voice-download", scx, cx);
        let (detector_hint, detector_action) = self.download_control(
            Some(DETECTOR_SLOT),
            DETECTOR_DOWNLOAD,
            "settings-voice-detector-download",
            scx,
            cx,
        );
        v_flex()
            .w_full()
            .child(
                row(
                    t,
                    s.title,
                    Some(hint.into()),
                    h_flex()
                        .items_center()
                        .gap(px_rems(6))
                        .child(choose)
                        .child(action),
                )
                .border_b_1()
                .border_color(t.border.hairline),
            )
            .child(row(
                t,
                s.detector,
                Some(detector_hint.into()),
                detector_action,
            ))
            .into_any_element()
    }

    fn download_control(
        &self,
        resource: Option<usize>,
        option: usize,
        id: &'static str,
        scx: &SectionCx,
        cx: &mut Context<SettingsView>,
    ) -> (String, AnyElement) {
        let t = scx.tokens;
        let s = &scx.strings.settings.voice_models;
        let (active, label, hint) = match resource {
            Some(index) => {
                let spec = self.resource(index);
                let state = self.state(index);
                let active = matches!(state, State::Downloading(_) | State::Cancelling);
                let action = if active { s.cancel } else { s.download };
                (
                    active,
                    format!("{action} {}", display_name(spec)),
                    format!("{} · {}", s.file_size(spec.size), s.status(state)),
                )
            }
            None => (false, s.download.to_owned(), s.restoring.to_owned()),
        };
        let enabled = resource.and_then(|index| self.available(index)).is_some();
        let description = if option == DETECTOR_DOWNLOAD {
            format!("{} {hint}", s.detector_description)
        } else {
            hint.clone()
        };
        let icon = if active {
            IconName::Close.into()
        } else {
            gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Download)
        };
        let action = crate::ui::icon_button(t, icon, false)
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .aria_description(description)
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
            })
            .when(scx.focused(option), |b| {
                b.aria_active_descendant()
                    .border_1()
                    .border_color(t.border.focus)
            })
            .when(enabled, |b| {
                b.cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.activate_option(option, window, cx);
                    }))
            })
            .when(!enabled, |b| b.opacity(0.5))
            .test_support();
        (hint, action.into_any_element())
    }
}
