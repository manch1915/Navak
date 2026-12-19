//! Strings of updates in both languages; they reach the views through
//! [`crate::i18n::Strings::update`].

use super::{Failure, Off};

/// Strings of updates.
#[derive(Debug)]
pub struct UpdateStrings {
    /// Status bar: checking.
    pub mark_checking: &'static str,
    /// Status bar: downloading `{v}`, `{p}` percent.
    pub mark_downloading: &'static str,
    /// Status bar: `{v}` downloaded and ready.
    pub mark_ready: &'static str,
    /// Status bar: `{v}` exists but this copy cannot install it.
    pub mark_available: &'static str,
    /// Status bar: installing `{v}`.
    pub mark_applying: &'static str,
    /// Status bar: the last check failed, `{reason}`.
    pub mark_failed: &'static str,
    /// Status bar: the engine of `{v}` did not start after the update.
    pub mark_engine_not_back: &'static str,
    /// Notice: `{v}` is the newest.
    pub up_to_date: &'static str,
    /// Notice: off, there is no address.
    pub off_no_address: &'static str,
    /// Notice: off, no keys in this build.
    pub off_no_keys: &'static str,
    /// Notice: off, `config.toml` unreadable.
    pub off_bad_settings: &'static str,
    /// Notice: a check runs already.
    pub busy: &'static str,
    /// Notice: the last check was `{n}` seconds too recent.
    pub too_soon: &'static str,
    /// Notice: nothing to apply yet.
    pub not_ready: &'static str,
    /// Notice: `{v}` exists, this copy cannot install it.
    pub not_installed: &'static str,
    /// Confirmation title, `{v}`.
    pub confirm_title: &'static str,
    /// Confirmation: `{n}` turns run, `{s}` seconds to finish.
    pub confirm_turns: &'static str,
    /// Confirmation: no turn runs.
    pub confirm_no_turns: &'static str,
    /// Confirmation: `{n}` queued messages are kept.
    pub confirm_queue: &'static str,
    /// Confirmation: the engine did not answer.
    pub confirm_unknown: &'static str,
    /// Confirmation: the window closes and comes back.
    pub confirm_restart: &'static str,
    /// Confirmation button: go.
    pub confirm_ok: &'static str,
    /// Confirmation button: no.
    pub confirm_cancel: &'static str,
    /// Notice: updated to `{v}`.
    pub updated: &'static str,
    /// Notice: `{v}` did not install, `{log}`.
    pub not_applied: &'static str,
    /// Notice: the engine of `{v}` did not start; a rollback is offered.
    pub engine_not_back_rollback: &'static str,
    /// Notice: the engine of `{v}` did not start, no rollback, `{log}`.
    pub engine_not_back_log: &'static str,
    /// Notice: nothing to go back to, `{log}`.
    pub rollback_none: &'static str,
    /// Notice: going back failed, `{reason}`.
    pub rollback_failed: &'static str,
    /// Notice: the update did not start, `{reason}`.
    pub apply_failed: &'static str,
    /// Reasons, by [`Failure`]; `{code}` and `{log}` are filled in.
    pub reasons: Reasons,
}

/// The reason of each [`Failure`].
#[derive(Debug)]
pub struct Reasons {
    /// [`Failure::Address`].
    pub address: &'static str,
    /// [`Failure::Network`].
    pub network: &'static str,
    /// [`Failure::Server`], `{code}`.
    pub server: &'static str,
    /// [`Failure::Signature`].
    pub signature: &'static str,
    /// [`Failure::SignatureFormat`].
    pub signature_format: &'static str,
    /// [`Failure::Expired`].
    pub expired: &'static str,
    /// [`Failure::Manifest`].
    pub manifest: &'static str,
    /// [`Failure::TooLarge`].
    pub too_large: &'static str,
    /// [`Failure::Damaged`].
    pub damaged: &'static str,
    /// [`Failure::Disk`].
    pub disk: &'static str,
    /// [`Failure::UpdaterNotStarted`].
    pub updater_not_started: &'static str,
    /// [`Failure::UpdaterFailed`], `{log}`.
    pub updater_failed: &'static str,
    /// [`Failure::Stopped`].
    pub stopped: &'static str,
}

impl UpdateStrings {
    /// Why updates are off.
    pub fn off(&self, off: Off) -> &'static str {
        match off {
            Off::NoAddress => self.off_no_address,
            Off::NoKeys => self.off_no_keys,
            Off::BadSettings => self.off_bad_settings,
        }
    }

    /// The reason of `failure`; `log` is `Update.exe`'s log.
    pub fn reason(&self, failure: &Failure, log: &str) -> String {
        let r = &self.reasons;
        match failure {
            Failure::Address => r.address.to_owned(),
            Failure::Network => r.network.to_owned(),
            Failure::Server(code) => r.server.replace("{code}", &code.to_string()),
            Failure::Signature => r.signature.to_owned(),
            Failure::SignatureFormat => r.signature_format.to_owned(),
            Failure::Expired => r.expired.to_owned(),
            Failure::Manifest => r.manifest.to_owned(),
            Failure::TooLarge => r.too_large.to_owned(),
            Failure::Damaged => r.damaged.to_owned(),
            Failure::Disk => r.disk.to_owned(),
            Failure::UpdaterNotStarted => r.updater_not_started.to_owned(),
            Failure::UpdaterFailed { .. } => r.updater_failed.replace("{log}", log),
            Failure::Stopped => r.stopped.to_owned(),
        }
    }
}

/// English.
pub const UPDATE_EN: UpdateStrings = UpdateStrings {
    mark_checking: "Checking for updates…",
    mark_downloading: "Downloading update {v}: {p}%",
    mark_ready: "Update {v} ready",
    mark_available: "Version {v} available",
    mark_applying: "Installing {v}…",
    mark_failed: "Update: {reason}",
    mark_engine_not_back: "Engine {v} did not start",
    up_to_date: "Navak {v} is the newest version.",
    off_no_address: "No update address configured. Download the next release manually.",
    off_no_keys: "Download the next release manually.",
    off_bad_settings: "Updates are off: config.toml could not be read.",
    busy: "An update check is already running.",
    too_soon: "Updates were checked a moment ago. Try again in {n} s.",
    not_ready: "No update is ready yet. Run “Check for updates” first.",
    not_installed: "Version {v} is available. This copy does not run from an installation, so it cannot update itself: install Navak, or build the new version.",
    confirm_title: "Restart and update to {v}?",
    confirm_turns: "Running turns: {n}. They get {s} s to finish, then they are stopped.",
    confirm_no_turns: "No turn is running.",
    confirm_queue: "Queued messages: {n}. They are kept and sent after the update.",
    confirm_unknown: "The engine did not answer. Sessions and the queue are saved when it stops.",
    confirm_restart: "Navak closes and opens again in the new version.",
    confirm_ok: "Restart and update",
    confirm_cancel: "Cancel",
    updated: "Navak was updated to {v}.",
    not_applied: "The update to {v} did not install; this version keeps working. Log: {log}",
    engine_not_back_rollback: "The engine of {v} did not start. Run “Revert to the previous version” from the command palette to go back.",
    engine_not_back_log: "The engine of {v} did not start, and there is no earlier version to go back to. Log: {log}",
    rollback_none: "There is no earlier version to go back to. Log: {log}",
    rollback_failed: "Going back did not start: {reason}",
    apply_failed: "The update did not start: {reason}. This version keeps working.",
    reasons: Reasons {
        address: "the manifest address must start with https://",
        network: "no connection to the update server",
        server: "the update server answered {code}",
        signature: "the update signature does not match the manifest or a trusted Navak key",
        signature_format: "Navak needs latest.json.minisig in prehashed Ed25519 (ED) format",
        expired: "the update information is out of date (is the clock right?)",
        manifest: "this version cannot read the update information",
        too_large: "the update is larger than allowed",
        damaged: "the update package is damaged or was replaced; it will be downloaded again",
        disk: "the updates folder cannot be read or written",
        updater_not_started: "Update.exe could not be started",
        updater_failed: "Update.exe ended with an error. Log: {log}",
        stopped: "the update service stopped",
    },
};

/// Russian.
pub const UPDATE_RU: UpdateStrings = UpdateStrings {
    mark_checking: "Проверка обновлений…",
    mark_downloading: "Загрузка обновления {v}: {p}%",
    mark_ready: "Обновление {v} готово",
    mark_available: "Доступна версия {v}",
    mark_applying: "Установка {v}…",
    mark_failed: "Обновление: {reason}",
    mark_engine_not_back: "Движок {v} не запустился",
    up_to_date: "Navak {v} — последняя версия.",
    off_no_address: "Адрес обновлений не задан. Следующий выпуск можно скачать вручную.",
    off_no_keys: "Следующий выпуск можно скачать вручную.",
    off_bad_settings: "Обновления выключены: не удалось прочитать config.toml.",
    busy: "Проверка обновлений уже идёт.",
    too_soon: "Обновления только что проверялись. Повторите через {n} с.",
    not_ready: "Обновление ещё не готово. Сначала выполните «Проверить обновления».",
    not_installed: "Доступна версия {v}. Эта копия запущена не из установки и обновить себя не может: установите Navak или соберите новую версию.",
    confirm_title: "Перезапустить и обновить до {v}?",
    confirm_turns: "Идёт ходов: {n}. Им дадут {s} с закончиться, потом остановят.",
    confirm_no_turns: "Ни один ход не идёт.",
    confirm_queue: "Сообщений в очереди: {n}. Они сохранятся и уйдут после обновления.",
    confirm_unknown: "Движок не ответил. Сессии и очередь сохраняются при его остановке.",
    confirm_restart: "Navak закроется и откроется уже в новой версии.",
    confirm_ok: "Перезапустить и обновить",
    confirm_cancel: "Отмена",
    updated: "Navak обновлён до {v}.",
    not_applied: "Обновление до {v} не установилось; эта версия работает как прежде. Журнал: {log}",
    engine_not_back_rollback: "Движок версии {v} не запустился. Чтобы вернуться, выполните в палитре команд «Вернуть прежнюю версию».",
    engine_not_back_log: "Движок версии {v} не запустился, а прежней версии для возврата нет. Журнал: {log}",
    rollback_none: "Прежней версии для возврата нет. Журнал: {log}",
    rollback_failed: "Возврат не начался: {reason}",
    apply_failed: "Обновление не началось: {reason}. Эта версия работает как прежде.",
    reasons: Reasons {
        address: "адрес манифеста должен начинаться с https://",
        network: "нет связи с сервером обновлений",
        server: "сервер обновлений ответил {code}",
        signature: "подпись не соответствует манифесту или доверенному ключу Navak",
        signature_format: "нужен файл latest.json.minisig в формате Ed25519 с предварительным хешированием (ED)",
        expired: "сведения об обновлении устарели (верны ли часы?)",
        manifest: "эта версия не может прочитать сведения об обновлении",
        too_large: "обновление больше допустимого",
        damaged: "пакет обновления повреждён или подменён; он будет скачан заново",
        disk: "папка обновлений недоступна для чтения или записи",
        updater_not_started: "не удалось запустить Update.exe",
        updater_failed: "Update.exe завершился с ошибкой. Журнал: {log}",
        stopped: "служба обновлений остановилась",
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_string_is_there_in_both_languages_with_its_holes() {
        for s in [&UPDATE_EN, &UPDATE_RU] {
            for (text, holes) in [
                (s.mark_downloading, &["{v}", "{p}"][..]),
                (s.mark_ready, &["{v}"]),
                (s.mark_available, &["{v}"]),
                (s.mark_applying, &["{v}"]),
                (s.mark_failed, &["{reason}"]),
                (s.mark_engine_not_back, &["{v}"]),
                (s.up_to_date, &["{v}"]),
                (s.too_soon, &["{n}"]),
                (s.not_installed, &["{v}"]),
                (s.confirm_title, &["{v}"]),
                (s.confirm_turns, &["{n}", "{s}"]),
                (s.confirm_queue, &["{n}"]),
                (s.updated, &["{v}"]),
                (s.not_applied, &["{v}", "{log}"]),
                (s.engine_not_back_rollback, &["{v}"]),
                (s.engine_not_back_log, &["{v}", "{log}"]),
                (s.rollback_none, &["{log}"]),
                (s.rollback_failed, &["{reason}"]),
                (s.apply_failed, &["{reason}"]),
                (s.reasons.server, &["{code}"]),
                (s.reasons.updater_failed, &["{log}"]),
            ] {
                for hole in holes {
                    assert!(text.contains(hole), "{text:?} lacks {hole}");
                }
            }
            for text in [
                s.mark_checking,
                s.off_no_address,
                s.off_no_keys,
                s.off_bad_settings,
                s.busy,
                s.not_ready,
                s.confirm_no_turns,
                s.confirm_unknown,
                s.confirm_restart,
                s.confirm_ok,
                s.confirm_cancel,
            ] {
                assert!(!text.is_empty());
            }
        }
    }
}
