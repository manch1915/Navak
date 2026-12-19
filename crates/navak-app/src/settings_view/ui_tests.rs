//! The settings screen's keys through GPUI's real dispatch, in a headless
//! window: a field standing for the message field, and the screen over it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Context, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Point, Render, Styled as _,
    TestAppContext, Window, WindowBounds, WindowOptions, div, px, size,
};

mod devices;
mod installed;

use super::model::Pane;
use super::registry::Deps;
use super::startup::SignIn;
use super::{SettingsView, bindings, window_keys};

struct Harness {
    field: Entity<InputState>,
    settings: Entity<SettingsView>,
    providers: Option<Entity<crate::providers::view::ProvidersPage>>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        window_keys(&self.settings, v_flex())
            .key_context(crate::sidebar::WINDOW_CONTEXT)
            .size_full()
            .child(div().child(Input::new(&self.field)))
            .child(self.settings.clone())
    }
}

/// A sign-in entry in memory, counting writes.
#[derive(Default)]
struct Memory {
    on: Mutex<bool>,
    writes: Mutex<usize>,
}

impl SignIn for Memory {
    fn read(&self) -> Result<bool, String> {
        Ok(self.on.lock().map(|on| *on).unwrap_or(false))
    }
    fn set(&self, on: bool) -> Result<(), String> {
        if let Ok(mut now) = self.on.lock() {
            *now = on;
        }
        if let Ok(mut writes) = self.writes.lock() {
            *writes += 1;
        }
        Ok(())
    }
    fn can_turn_on(&self) -> bool {
        true
    }
}

type Seen = Rc<RefCell<Vec<&'static str>>>;

fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Harness>, Arc<Memory>, Seen) {
    open_with(cx, false)
}

fn open_with(
    cx: &mut TestAppContext,
    with_providers: bool,
) -> (AnyWindowHandle, Entity<Harness>, Arc<Memory>, Seen) {
    open_with_models(
        cx,
        with_providers,
        crate::voice_models::VoiceModels::fixture(None).0,
    )
}

fn open_with_models(
    cx: &mut TestAppContext,
    with_providers: bool,
    models: crate::voice_models::VoiceModels,
) -> (AnyWindowHandle, Entity<Harness>, Arc<Memory>, Seen) {
    open_with_pages(cx, with_providers, models, None)
}

fn open_with_pages(
    cx: &mut TestAppContext,
    with_providers: bool,
    models: crate::voice_models::VoiceModels,
    devices: Option<Entity<super::devices::Page>>,
) -> (AnyWindowHandle, Entity<Harness>, Arc<Memory>, Seen) {
    open_with_installed(cx, with_providers, models, devices, None)
}

fn open_with_installed(
    cx: &mut TestAppContext,
    with_providers: bool,
    models: crate::voice_models::VoiceModels,
    devices: Option<Entity<super::devices::Page>>,
    plugins: Option<Entity<super::plugins::Page>>,
) -> (AnyWindowHandle, Entity<Harness>, Arc<Memory>, Seen) {
    cx.update(gpui_kit::init);
    cx.update(|cx| cx.bind_keys(bindings()));
    let memory = Arc::new(Memory::default());
    let seen: Seen = Rc::new(RefCell::new(Vec::new()));
    let sign_in = Arc::clone(&memory);
    let (handle, harness) = cx.update(|cx| {
        let log = seen.clone();
        cx.on_action(move |_: &crate::look::ThemeLight, _| log.borrow_mut().push("light"));
        let log = seen.clone();
        cx.on_action(move |_: &crate::look::AccentTeal, _| log.borrow_mut().push("teal"));
        let bounds = Bounds {
            origin: Point::default(),
            size: size(px(1100.), px(800.)),
        };
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| {
                let themes = crate::theme::embedded_themes().expect("themes");
                crate::theme::install(
                    themes,
                    crate::theme::ThemeChoice::Dark,
                    crate::theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                let strings = crate::i18n::Language::Russian.strings();
                cx.new(|cx| {
                    let field = cx.new(|cx| InputState::new(window, cx));
                    let update = cx.new(|_| crate::update::view::UpdateView::new(strings, None));
                    let providers = with_providers.then(|| {
                        cx.new(|cx| crate::providers::view::ProvidersPage::new(strings, window, cx))
                    });
                    let page = providers.clone();
                    let settings = cx.new(|cx| {
                        SettingsView::with_models(
                            Deps {
                                strings,
                                update,
                                sign_in,
                                providers: page,
                                compat: None,
                                telegram: None,
                                plugins,
                                devices,
                            },
                            models,
                            cx,
                        )
                    });
                    Harness {
                        field,
                        settings,
                        providers,
                    }
                })
            },
        )
        .expect("a test window")
    });
    cx.update_window(handle, |_, window, cx| {
        let field = harness.read(cx).field.read(cx).focus_handle(cx);
        window.focus(&field, cx);
        window.render_frame(cx);
    })
    .expect("the window");
    (handle, harness, memory, seen)
}

#[gpui_kit::test]
fn dictation_model_requests_start_only_on_the_download_control(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let (models, requests) = crate::voice_models::VoiceModels::fixture(Some(dir.path().into()));
    let (handle, _, _, _) = open_with_models(cx, true, models);
    // Settings → Appearance → Providers → Keys → Updates → Base → Small.
    for key in ["ctrl-,", "down", "down", "down", "enter", "down"] {
        press(cx, handle, key);
    }
    cx.update_window(handle, |_, window, _| {
        let base = window.find("base-q5_1");
        let small = window.find("small-q5_1");
        assert_eq!(
            window.find("settings-voice-models").role(),
            Some(gpui_kit::Role::RadioGroup)
        );
        assert_eq!(base.role(), Some(gpui_kit::Role::RadioButton));
        assert_eq!(small.role(), Some(gpui_kit::Role::RadioButton));
        assert_eq!(base.label(), Some("Base Q5"));
        assert_eq!(small.label(), Some("Small Q5"));
        assert_eq!(base.checked(), Some(true));
        assert_eq!(small.checked(), Some(false));
    })
    .unwrap();
    press(cx, handle, "enter");
    cx.update_window(handle, |_, window, _| {
        assert_eq!(window.find("base-q5_1").checked(), Some(false));
        assert_eq!(window.find("small-q5_1").checked(), Some(true));
        let download = window.find("settings-voice-download");
        assert_eq!(download.label(), Some("Скачать Small Q5"));
        assert_eq!(download.description(), Some("3 Б · Файл не установлен"));
    })
    .unwrap();
    assert_eq!(
        requests.load(Ordering::Relaxed),
        0,
        "selecting a model leaves the transport idle"
    );
    assert!(!dir.path().join("models").exists());
    assert_eq!(
        std::fs::read(dir.path().join("window/voice-model.json")).unwrap(),
        br#""small-q5_1""#
    );
    press(cx, handle, "down");
    press(cx, handle, "enter");
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    assert_eq!(
        std::fs::read(dir.path().join("models/small.bin")).unwrap(),
        b"abc"
    );
    press(cx, handle, "enter");
    assert_eq!(
        requests.load(Ordering::Relaxed),
        1,
        "verified model stays installed"
    );
    assert!(!dir.path().join("models/detector.bin").exists());
    press(cx, handle, "down");
    assert_eq!(
        requests.load(Ordering::Relaxed),
        1,
        "focus never starts a download"
    );
    press(cx, handle, "enter");
    assert_eq!(requests.load(Ordering::Relaxed), 2);
    assert_eq!(
        std::fs::read(dir.path().join("models/detector.bin")).unwrap(),
        b"abc"
    );
    assert_eq!(
        std::fs::read(dir.path().join("window/voice-model.json")).unwrap(),
        br#""small-q5_1""#
    );
    press(cx, handle, "enter");
    assert_eq!(requests.load(Ordering::Relaxed), 2);
}

#[gpui_kit::test]
fn speech_detector_can_be_downloaded_alone_in_application_settings(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let (models, requests) = crate::voice_models::VoiceModels::fixture(Some(dir.path().into()));
    let (handle, harness, _, _) = open_with_models(cx, true, models);
    let view = settings(cx, &harness);
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.open(Some("updates"), window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    for key in ["enter", "down", "down", "down"] {
        press(cx, handle, key);
    }
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    assert_eq!(
        view.read_with(cx, |v, _| v.cursor().focused_option()),
        Some(3)
    );
    press(cx, handle, "enter");
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    assert_eq!(
        std::fs::read(dir.path().join("models/detector.bin")).unwrap(),
        b"abc"
    );
    assert!(!dir.path().join("models/base.bin").exists());
    assert!(!dir.path().join("models/small.bin").exists());
    press(cx, handle, "left");
    assert_eq!(view.read_with(cx, |v, _| v.cursor().pane()), Pane::Sections);
}

#[gpui_kit::test]
fn the_last_model_choice_survives_immediate_close_and_reopen(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let (first, requests) = crate::voice_models::VoiceModels::fixture(Some(data.into()));
    let (next, reopened_requests) = crate::voice_models::VoiceModels::fixture(Some(data.into()));
    let (handle, harness, _, _) = open_with_models(cx, false, first);
    let view = settings(cx, &harness);
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.open(Some("updates"), window, cx);
            for option in [1, 0, 1] {
                view.activate_option(option, window, cx);
            }
            view.close(window, cx);
            // Drop the old settings state before the executor gets another turn.
            let update = cx.new(|_| crate::update::view::UpdateView::new(view.strings, None));
            let at = view.cursor().section();
            view.sections[at] = Box::new(super::updates::Updates::with_models(update, next));
            assert_eq!(
                std::fs::read(data.join("window/voice-model.json")).unwrap(),
                br#""small-q5_1""#
            );
            view.open(Some("updates"), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    assert_eq!(reopened_requests.load(Ordering::Relaxed), 0);
    assert!(!data.join("models").exists());
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.activate_option(crate::voice_models::MODEL_DOWNLOAD, window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(reopened_requests.load(Ordering::Relaxed), 1);
    assert_eq!(
        std::fs::read(data.join("models/small.bin")).unwrap(),
        b"abc"
    );
}

fn press(cx: &mut TestAppContext, handle: AnyWindowHandle, keys: &str) {
    cx.update_window(handle, |_, window, cx| window.press(keys, cx))
        .expect("the window");
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("the window");
}

fn settings(cx: &mut TestAppContext, harness: &Entity<Harness>) -> Entity<SettingsView> {
    harness.read_with(cx, |h, _| h.settings.clone())
}

#[gpui_kit::test]
fn ctrl_comma_opens_and_escape_gives_focus_back(cx: &mut TestAppContext) {
    let (handle, harness, _, _) = open(cx);
    press(cx, handle, "ctrl-,");
    let view = settings(cx, &harness);
    assert!(view.read_with(cx, |v, _| v.is_open()));
    let focused = cx
        .update_window(handle, |_, window, cx| view.read(cx).has_focus(window, cx))
        .expect("the window");
    assert!(focused, "the screen takes the keys");
    press(cx, handle, "escape");
    assert!(!view.read_with(cx, |v, _| v.is_open()));
    let back = cx
        .update_window(handle, |_, window, cx| {
            harness
                .read(cx)
                .field
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        })
        .expect("the window");
    assert!(back, "focus is back in the field");
}

#[gpui_kit::test]
fn arrows_choose_a_section_and_enter_applies_an_option(cx: &mut TestAppContext) {
    let (handle, harness, _, seen) = open(cx);
    press(cx, handle, "ctrl-,");
    let view = settings(cx, &harness);
    assert_eq!(
        view.read_with(cx, |v, _| v.section_ids()),
        ["appearance", "keys", "updates", "startup"]
    );
    // Into the appearance options: dark, light, … ; `↓` to light, `Enter`.
    press(cx, handle, "enter");
    assert_eq!(view.read_with(cx, |v, _| v.cursor().pane()), Pane::Options);
    press(cx, handle, "down");
    press(cx, handle, "enter");
    // Two more to the second accent.
    press(cx, handle, "down");
    press(cx, handle, "down");
    press(cx, handle, "down");
    press(cx, handle, "space");
    assert_eq!(*seen.borrow(), ["light", "teal"]);
    // Back to the list, down to the keys section.
    press(cx, handle, "left");
    press(cx, handle, "down");
    let cursor = view.read_with(cx, |v, _| v.cursor());
    assert_eq!((cursor.section(), cursor.pane()), (1, Pane::Sections));
    press(cx, handle, "ctrl-tab");
    press(cx, handle, "ctrl-tab");
    assert_eq!(view.read_with(cx, |v, _| v.cursor().section()), 3);
    press(cx, handle, "ctrl-tab");
    assert_eq!(view.read_with(cx, |v, _| v.cursor().section()), 0, "round");
}

#[gpui_kit::test]
fn the_startup_switch_turns_from_the_keyboard(cx: &mut TestAppContext) {
    let (handle, harness, memory, _) = open(cx);
    press(cx, handle, "ctrl-,");
    press(cx, handle, "ctrl-shift-tab");
    let view = settings(cx, &harness);
    assert_eq!(view.read_with(cx, |v, _| v.cursor().section()), 3);
    cx.run_until_parked();
    press(cx, handle, "enter");
    press(cx, handle, "enter");
    cx.run_until_parked();
    assert_eq!(memory.writes.lock().map(|w| *w).unwrap_or(0), 1);
    assert!(memory.read().unwrap_or(false), "turned on");
}

/// Opens the screen on the providers section with a new provider's key typed.
fn typed_key(
    cx: &mut TestAppContext,
) -> (
    AnyWindowHandle,
    Entity<SettingsView>,
    Entity<crate::providers::view::ProvidersPage>,
) {
    use crate::providers::{Field, Opt};
    let (handle, harness, _, _) = open_with(cx, true);
    let view = settings(cx, &harness);
    let page = harness
        .read_with(cx, |h, _| h.providers.clone())
        .expect("the providers");
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.open(Some("providers"), window, cx));
        page.update(cx, |page, cx| page.activate(&Opt::Add, window, cx));
        let key = page
            .read(cx)
            .input(Field::Key)
            .cloned()
            .expect("the key field");
        key.update(cx, |key, cx| {
            key.set_value("sample-not-a-real-key", window, cx)
        });
    })
    .expect("the window");
    cx.run_until_parked();
    let typed = page.read_with(cx, |page, cx| {
        page.input(Field::Key)
            .map(|key| key.read(cx).value().to_string())
    });
    assert_eq!(typed.as_deref(), Some("sample-not-a-real-key"));
    (handle, view, page)
}

fn key_left(
    cx: &mut TestAppContext,
    page: &Entity<crate::providers::view::ProvidersPage>,
) -> String {
    page.read_with(cx, |page, cx| {
        page.input(crate::providers::Field::Key)
            .map(|key| key.read(cx).value().to_string())
            .unwrap_or_default()
    })
}

#[gpui_kit::test]
fn tab_from_models_and_enter_choose_the_responses_api(cx: &mut TestAppContext) {
    use crate::providers::{Field, Opt};
    use navak_core::provider::Compat;

    let (handle, view, page) = typed_key(cx);
    let option = |cx: &mut TestAppContext, opt| {
        page.read_with(cx, |p, _| p.board().index_of(&opt).expect("form option"))
    };
    let models = option(cx, Opt::Field(Field::Models));
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.activate_option(models, window, cx));
    })
    .expect("the window");
    cx.run_until_parked();
    press(cx, handle, "tab");
    assert_eq!(
        view.read_with(cx, |v, _| v.cursor().focused_option()),
        Some(option(cx, Opt::Api(Compat::Anthropic)))
    );
    press(cx, handle, "down");
    press(cx, handle, "enter");
    assert_eq!(
        page.read_with(cx, |p, _| p.board().form().expect("open form").compat()),
        Compat::OpenAiResponses
    );
    assert_eq!(key_left(cx, &page), "sample-not-a-real-key");
}

#[gpui_kit::test]
fn closing_the_settings_closes_the_provider_form_and_empties_the_key(cx: &mut TestAppContext) {
    let (handle, view, page) = typed_key(cx);
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.close(window, cx));
    })
    .expect("the window");
    cx.run_until_parked();
    assert_eq!(key_left(cx, &page), "");
    assert!(page.read_with(cx, |page, _| page.board().form().is_none()));
}

#[gpui_kit::test]
fn leaving_the_providers_section_closes_its_form_and_empties_the_key(cx: &mut TestAppContext) {
    let (handle, view, page) = typed_key(cx);
    // Back to the section list and up to the next section.
    cx.update_window(handle, |_, window, cx| {
        window.focus(&view.read(cx).focus.clone(), cx);
    })
    .expect("the window");
    press(cx, handle, "ctrl-tab");
    assert!(view.read_with(cx, |v, _| v.is_open()));
    assert_ne!(
        view.read_with(cx, |v, _| v.section_ids()[v.cursor().section()]),
        "providers"
    );
    assert_eq!(key_left(cx, &page), "");
    assert!(page.read_with(cx, |page, _| page.board().form().is_none()));
}
