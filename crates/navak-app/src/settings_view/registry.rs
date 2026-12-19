//! The one place sections of the settings screen are registered.
//!
//! To add a section: write a type implementing [`super::section::Section`]
//! in a module of its own under `settings_view/`, give its strings to
//! [`super::strings::SettingsStrings`], and add one line to [`sections`]
//! where it should stand in the list. The list, the keyboard, the heading,
//! the scrolling and `--settings=<id>` follow from the trait.

use std::sync::Arc;

use gpui_kit::Entity;

use super::appearance::Appearance;
use super::keys::Keys;
use super::providers::Providers;
use super::section::Section;
use super::startup::{RunKeySignIn, SignIn, Startup};
use super::updates::Updates;
use crate::i18n::Strings;
use crate::update::view::UpdateView;

/// What sections need from the window.
pub struct Deps {
    /// The window's texts.
    pub strings: &'static Strings,
    /// Updates: their state and commands.
    pub update: Entity<UpdateView>,
    /// The sign-in entry of the engine.
    pub sign_in: Arc<dyn SignIn>,
    /// The model providers, when the window keeps them.
    pub providers: Option<Entity<crate::providers::view::ProvidersPage>>,
    /// The compatibility check, when the window keeps it.
    pub compat: Option<Entity<crate::compat::view::CompatView>>,
    /// The local owner's paired devices.
    pub devices: Option<Entity<super::devices::Page>>,
    pub(crate) plugins: Option<Entity<super::plugins::Page>>,
    /// The owner controls of this window's Telegram service.
    pub telegram: Option<Entity<super::telegram::Page>>,
}

impl Deps {
    /// The window's own: the real sign-in entry.
    pub fn new(strings: &'static Strings, update: Entity<UpdateView>) -> Self {
        Self {
            strings,
            update,
            sign_in: Arc::new(RunKeySignIn::new()),
            providers: None,
            compat: None,
            telegram: None,
            plugins: None,
            devices: None,
        }
    }

    /// With the providers section.
    pub fn with_providers(
        mut self,
        providers: Entity<crate::providers::view::ProvidersPage>,
    ) -> Self {
        self.providers = Some(providers);
        self
    }

    /// With the compatibility check's section.
    pub fn with_compat(mut self, compat: Entity<crate::compat::view::CompatView>) -> Self {
        self.compat = Some(compat);
        self
    }

    /// Include the devices page connected to the engine.
    pub fn with_devices(mut self, page: Entity<super::devices::Page>) -> Self {
        self.devices = Some(page);
        self
    }

    pub(crate) fn with_plugins(mut self, page: Entity<super::plugins::Page>) -> Self {
        self.plugins = Some(page);
        self
    }

    /// Include Telegram settings connected to the engine.
    pub fn with_telegram(mut self, page: Entity<super::telegram::Page>) -> Self {
        self.telegram = Some(page);
        self
    }
}

/// Every section, in the order of the list.
pub fn sections(deps: Deps) -> Vec<Box<dyn Section>> {
    sections_with_models(deps, crate::voice_models::VoiceModels::default())
}

pub(super) fn sections_with_models(
    deps: Deps,
    models: crate::voice_models::VoiceModels,
) -> Vec<Box<dyn Section>> {
    let mut sections: Vec<Box<dyn Section>> = vec![
        Box::new(Appearance),
        Box::new(Keys::new(deps.strings)),
        Box::new(Updates::with_models(deps.update, models)),
        Box::new(Startup::new(deps.sign_in)),
    ];
    if let Some(providers) = deps.providers {
        sections.insert(1, Box::new(Providers::new(deps.strings, providers)));
    }
    if let Some(compat) = deps.compat {
        sections.push(Box::new(crate::compat::view::CompatSection::new(
            deps.strings,
            compat,
        )));
    }
    if let Some(page) = deps.devices {
        sections.push(Box::new(super::devices::Devices::new(page)));
    }
    if let Some(page) = deps.telegram {
        sections.push(Box::new(super::telegram::TelegramSection::new(page)));
    }
    if let Some(page) = deps.plugins {
        sections.push(Box::new(super::plugins::Installed::new(page)));
    }
    sections
}
