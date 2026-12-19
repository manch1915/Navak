//! Texts of the settings screen, in both languages. They reach the views
//! through [`crate::i18n::Strings::settings`].

/// The settings screen's texts.
#[derive(Debug)]
pub struct SettingsStrings {
    pub(crate) voice_models: crate::voice_models::Labels,
    /// Devices paired with the local engine.
    pub devices: super::devices::Labels,
    /// Telegram settings and pairing controls.
    pub telegram: super::telegram::Labels,
    pub(crate) plugins: super::plugins::Labels,
    /// The screen's heading.
    pub title: &'static str,
    /// The close button's tooltip.
    pub close: &'static str,
    /// Shortcuts while the section's options have focus.
    pub footer: &'static str,
    /// Shortcuts while the section list has focus.
    pub section_keys: &'static str,

    /// Section: how the window looks.
    pub appearance: &'static str,
    /// What the appearance section holds.
    pub appearance_hint: &'static str,
    /// Row: the theme.
    pub theme: &'static str,
    /// The theme row's hint.
    pub theme_hint: &'static str,
    /// The theme choices: dark, light, as Windows.
    pub themes: [&'static str; 3],
    /// Row: the accent colour.
    pub accent: &'static str,
    /// The accent row's hint.
    pub accent_hint: &'static str,
    /// The accent choices, in [`crate::settings_view::appearance::ACCENTS`] order.
    pub accents: [&'static str; 6],
    /// Row: the cast of the neutral colours.
    pub tint: &'static str,
    /// The tint row's hint.
    pub tint_hint: &'static str,
    /// The tint choices: graphite, neutral, warm.
    pub tints: [&'static str; 3],

    /// Section: the key map.
    pub keys: &'static str,
    /// What the keys section holds.
    pub keys_hint: &'static str,

    /// Section: updates.
    pub updates: &'static str,
    /// What the updates section holds.
    pub updates_hint: &'static str,
    /// Row: the running version.
    pub version: &'static str,
    /// Row: what the last check found.
    pub status: &'static str,
    /// Status: on, nothing checked yet.
    pub status_idle: &'static str,
    /// Status: a check runs.
    pub status_checking: &'static str,
    /// Button: check now.
    pub check_now: &'static str,
    /// Button: restart into the downloaded version.
    pub restart_update: &'static str,
    /// Button: back to the previous version.
    pub revert: &'static str,
    /// Row: how often updates are looked for.
    pub auto_check: &'static str,
    /// The interval; `{n}` is hours.
    pub auto_every: &'static str,
    /// Automatic checks are off.
    pub auto_off: &'static str,
    /// Where the interval is set.
    pub auto_hint: &'static str,

    /// Section: starting with Windows.
    pub startup: &'static str,
    /// What the startup section holds.
    pub startup_hint: &'static str,
    /// Row: start the engine at sign-in.
    pub autostart: &'static str,
    /// The autostart row's hint.
    pub autostart_hint: &'static str,
    /// The switch is on.
    pub on: &'static str,
    /// The switch is off.
    pub off: &'static str,
    /// The entry is being read or written.
    pub reading: &'static str,
    /// The entry could not be changed or read; `{reason}` follows.
    pub autostart_failed: &'static str,
    /// No engine next to the window: nothing to register.
    pub autostart_unavailable: &'static str,
}

/// English.
pub const SETTINGS_EN: SettingsStrings = SettingsStrings {
    voice_models: crate::voice_models::EN,
    devices: super::devices::EN,
    telegram: super::telegram::EN,
    plugins: super::plugins::EN,
    title: "Settings",
    close: "Close settings",
    footer: "↑↓ Choose · Enter Apply · ← Back to sections",
    section_keys: "↑↓ Choose section · → Options · Ctrl+Tab Next section",

    appearance: "Appearance",
    appearance_hint: "Colours of the window. Changes apply at once and are remembered.",
    theme: "Theme",
    theme_hint: "As Windows follows its light or dark app mode.",
    themes: ["Dark", "Light", "As Windows"],
    accent: "Accent",
    accent_hint: "The colour of the main button, focus and selection.",
    accents: ["Navak", "Teal", "Violet", "Green", "Rose", "As Windows"],
    tint: "Neutrals",
    tint_hint: "The cast of greys: surfaces, lines and quiet text.",
    tints: ["Graphite", "Neutral", "Warm"],

    keys: "Keys",
    keys_hint: "Every key of the window, by where it works. Ctrl+/ shows them over any screen.",

    updates: "Updates",
    updates_hint: "Download local dictation models and manage Navak updates.",
    version: "Version",
    status: "Status",
    status_idle: "Not checked yet",
    status_checking: "Checking…",
    check_now: "Check now",
    restart_update: "Restart and update",
    revert: "Revert to the previous version",
    auto_check: "Automatic check",
    auto_every: "Every {n} h",
    auto_off: "Off",
    auto_hint: "Set in config.toml, section [update].",

    startup: "Startup",
    startup_hint: "What runs when you sign in to Windows.",
    autostart: "Start the engine at sign-in",
    autostart_hint: "The engine keeps sessions and the queue while the window is closed. Installing turns this on unless you turned it off.",
    on: "On",
    off: "Off",
    reading: "Reading…",
    autostart_failed: "Could not change it: {reason}",
    autostart_unavailable: "No engine next to this window: this copy cannot start one at sign-in.",
};

/// Russian.
pub const SETTINGS_RU: SettingsStrings = SettingsStrings {
    voice_models: crate::voice_models::RU,
    devices: super::devices::RU,
    telegram: super::telegram::RU,
    plugins: super::plugins::RU,
    title: "Настройки",
    close: "Закрыть настройки",
    footer: "↑↓ Выбор · Enter Применить · ← К разделам",
    section_keys: "↑↓ Выбор раздела · → Параметры · Ctrl+Tab Следующий раздел",

    appearance: "Внешний вид",
    appearance_hint: "Цвета окна. Меняются сразу и запоминаются.",
    theme: "Тема",
    theme_hint: "«Как в Windows» следует светлому или тёмному режиму приложений.",
    themes: ["Тёмная", "Светлая", "Как в Windows"],
    accent: "Акцент",
    accent_hint: "Цвет главной кнопки, фокуса и выделения.",
    accents: [
        "Navak",
        "Бирюзовый",
        "Фиолетовый",
        "Зелёный",
        "Розовый",
        "Как в Windows",
    ],
    tint: "Оттенок серого",
    tint_hint: "Поверхности, линии и приглушённый текст.",
    tints: ["Графит", "Нейтральный", "Тёплый"],

    keys: "Клавиши",
    keys_hint: "Все сочетания окна по месту, где они работают. Ctrl+/ показывает их поверх любого экрана.",

    updates: "Обновления",
    updates_hint: "Скачивание моделей для диктовки и обновления Navak.",
    version: "Версия",
    status: "Состояние",
    status_idle: "Ещё не проверялось",
    status_checking: "Проверяю…",
    check_now: "Проверить сейчас",
    restart_update: "Перезапустить и обновить",
    revert: "Вернуть прежнюю версию",
    auto_check: "Автоматическая проверка",
    auto_every: "Раз в {n} ч",
    auto_off: "Выключена",
    auto_hint: "Задаётся в config.toml, раздел [update].",

    startup: "Запуск",
    startup_hint: "Что запускается при входе в Windows.",
    autostart: "Запускать движок при входе в Windows",
    autostart_hint: "Движок держит сессии и очередь, пока окно закрыто. Установка включает это, если вы не выключали.",
    on: "Включено",
    off: "Выключено",
    reading: "Читаю…",
    autostart_failed: "Не удалось изменить: {reason}",
    autostart_unavailable: "Рядом с окном нет движка: эта копия не может запускать его при входе.",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_is_translated() {
        let pairs = [
            (SETTINGS_EN.title, SETTINGS_RU.title),
            (SETTINGS_EN.appearance, SETTINGS_RU.appearance),
            (SETTINGS_EN.keys, SETTINGS_RU.keys),
            (SETTINGS_EN.updates, SETTINGS_RU.updates),
            (SETTINGS_EN.startup, SETTINGS_RU.startup),
            (SETTINGS_EN.autostart, SETTINGS_RU.autostart),
            (SETTINGS_EN.footer, SETTINGS_RU.footer),
            (SETTINGS_EN.section_keys, SETTINGS_RU.section_keys),
        ];
        for (en, ru) in pairs {
            assert!(!en.is_empty() && !ru.is_empty());
            assert_ne!(en, ru);
        }
        assert!(SETTINGS_EN.auto_every.contains("{n}"));
        assert!(SETTINGS_RU.auto_every.contains("{n}"));
        assert!(SETTINGS_RU.autostart_failed.contains("{reason}"));
    }
}
