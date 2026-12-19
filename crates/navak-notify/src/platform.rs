//! Windows backend: AppUserModelID registration in `HKEY_CURRENT_USER` and WinRT toasts
//! through the safe projections of the `windows` crate.

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{
    NotificationSetting, ToastNotification, ToastNotificationManager, ToastNotifier,
};
use windows::core::HSTRING;
use windows_registry::CURRENT_USER;

use crate::{APP_ID, DISPLAY_NAME, Error, REGISTRATION_KEY, ToastContent};

/// Set after the registration was confirmed once, so later notifications skip the registry.
static REGISTERED: AtomicBool = AtomicBool::new(false);

pub(crate) fn ensure_registered() -> Result<(), Error> {
    if REGISTERED.load(Ordering::Acquire) {
        return Ok(());
    }
    let register = |error: windows::core::Error| Error::Register {
        code: error.code().0,
        message: error.message(),
    };
    // Unpackaged apps have no manifest to declare their identity. Since Windows 10 the shell
    // reads the display name (and optional icon) of such an id from this key, which needs no
    // Start-menu shortcut, no COM activator and no administrator rights.
    let key = CURRENT_USER.create(REGISTRATION_KEY).map_err(register)?;
    let current = key.get_string("DisplayName").ok();
    if current.as_deref() != Some(DISPLAY_NAME) {
        key.set_string("DisplayName", DISPLAY_NAME)
            .map_err(register)?;
    }
    REGISTERED.store(true, Ordering::Release);
    Ok(())
}

pub(crate) fn show(content: &ToastContent) -> Result<(), Error> {
    ensure_registered()?;
    enter_mta();

    let notifier = notifier()?;
    // A disabled app makes `Show` succeed silently; report it so the caller can log why
    // nothing appeared. Reading the setting can fail on some builds for ids without a
    // shortcut, which says nothing about delivery, so only a definite "disabled" is an error.
    if let Ok(setting) = notifier.Setting()
        && let Some(reason) = disabled_reason(setting)
    {
        return Err(Error::Disabled(reason));
    }

    let document = XmlDocument::new().map_err(show_error("create XML document"))?;
    document
        .LoadXml(&HSTRING::from(content.xml.as_str()))
        .map_err(show_error("parse toast XML"))?;
    let toast = ToastNotification::CreateToastNotification(&document)
        .map_err(show_error("create toast"))?;
    toast
        .SetTag(&HSTRING::from(content.tag.as_str()))
        .map_err(show_error("set tag"))?;
    toast
        .SetGroup(&HSTRING::from(content.group))
        .map_err(show_error("set group"))?;
    notifier.Show(&toast).map_err(show_error("show toast"))
}

pub(crate) fn is_in_action_center(tag: &str) -> Result<bool, Error> {
    enter_mta();
    let history = ToastNotificationManager::History().map_err(show_error("open history"))?;
    let toasts = history
        .GetHistoryWithId(&HSTRING::from(APP_ID))
        .map_err(show_error("read history"))?;
    let count = toasts.Size().map_err(show_error("read history"))?;
    for index in 0..count {
        let toast = toasts.GetAt(index).map_err(show_error("read history"))?;
        if toast.Tag().map_err(show_error("read history"))? == tag {
            return Ok(true);
        }
    }
    Ok(false)
}

fn notifier() -> Result<ToastNotifier, Error> {
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))
        .map_err(show_error("create notifier"))
}

/// Joins the process to the multithreaded apartment once, so calls work from any thread
/// (`spawn_blocking` workers are not COM-initialised). The apartment is kept for the life of
/// the process on purpose: `windows` caches agile activation factories in statics, and
/// uninitialising COM under them would leave dangling pointers. Keeping the MTA costs no
/// thread; it is only a usage count inside COM.
fn enter_mta() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // A failure is not fatal: `windows` joins the MTA by itself on the first activation
        // if COM is not initialised, and that activation reports the real error if any.
        let _ = windows::core::init_mta();
    });
}

fn disabled_reason(setting: NotificationSetting) -> Option<&'static str> {
    match setting {
        NotificationSetting::Enabled => None,
        NotificationSetting::DisabledForApplication => Some("turned off for this app"),
        NotificationSetting::DisabledForUser => Some("turned off for all apps"),
        NotificationSetting::DisabledByGroupPolicy => Some("turned off by group policy"),
        NotificationSetting::DisabledByManifest => Some("turned off by the app manifest"),
        _ => None,
    }
}

fn show_error(stage: &'static str) -> impl Fn(windows::core::Error) -> Error {
    move |error| Error::Show {
        stage,
        code: error.code().0,
        message: error.message(),
    }
}
