use super::{Failure, State};

#[derive(Debug)]
pub(crate) struct Labels {
    pub(super) title: &'static str,
    pub(super) detector: &'static str,
    pub(super) detector_description: &'static str,
    byte: &'static str,
    bytes: &'static str,
    pub(super) download: &'static str,
    pub(super) cancel: &'static str,
    pub(super) restoring: &'static str,
    checking: &'static str,
    missing: &'static str,
    installed: &'static str,
    downloading: &'static str,
    cancelling: &'static str,
    cancelled: &'static str,
    network: &'static str,
    disk: &'static str,
    integrity: &'static str,
}

impl Labels {
    pub(super) fn file_size(&self, bytes: u64) -> String {
        let unit = if bytes == 1 { self.byte } else { self.bytes };
        format!("{} {unit}", crate::i18n::group_digits(bytes))
    }

    pub(super) fn status(&self, state: State) -> String {
        match state {
            State::Checking => self.checking,
            State::Missing => self.missing,
            State::Installed => self.installed,
            State::Downloading(percent) => return format!("{} {percent}%", self.downloading),
            State::Cancelling => self.cancelling,
            State::Failed(Failure::Cancelled) => self.cancelled,
            State::Failed(Failure::Network) => self.network,
            State::Failed(Failure::Disk) => self.disk,
            State::Failed(Failure::Integrity) => self.integrity,
        }
        .to_owned()
    }
}

pub(crate) const EN: Labels = Labels {
    title: "Local dictation model",
    detector: "Speech detector",
    detector_description: "Optional. Checks for speech before transcription.",
    byte: "byte",
    bytes: "bytes",
    download: "Download",
    cancel: "Cancel download of",
    restoring: "Reading settings…",
    checking: "Checking file…",
    missing: "Not installed",
    installed: "Installed and verified",
    downloading: "Downloading",
    cancelling: "Cancelling…",
    cancelled: "Download cancelled",
    network: "Download failed. Try again.",
    disk: "Cannot access the models folder",
    integrity: "File verification failed. Download again.",
};

pub(crate) const RU: Labels = Labels {
    title: "Модель для диктовки",
    detector: "Детектор речи",
    detector_description: "Дополнительно проверяет наличие речи перед распознаванием.",
    byte: "Б",
    bytes: "Б",
    download: "Скачать",
    cancel: "Отменить загрузку",
    restoring: "Читаю настройки…",
    checking: "Проверяю файл…",
    missing: "Файл не установлен",
    installed: "Файл установлен и проверен",
    downloading: "Загрузка",
    cancelling: "Отменяю…",
    cancelled: "Загрузка отменена",
    network: "Не удалось скачать. Попробуйте ещё раз.",
    disk: "Нет доступа к папке моделей",
    integrity: "Файл не прошёл проверку. Скачайте ещё раз.",
};
