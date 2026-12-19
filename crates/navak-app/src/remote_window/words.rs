//! Labels of the server window.
use super::client::Problem;
use navak_app::i18n::Language;

pub(super) struct Words {
    pub(super) server: &'static str,
    pub(super) connected: &'static str,
    pub(super) sessions: &'static str,
    pub(super) loading: &'static str,
    pub(super) empty: &'static str,
    pub(super) untitled: &'static str,
    pub(super) pair: &'static str,
    pub(super) code: &'static str,
    pub(super) compare: &'static str,
    pub(super) comparison_code: &'static str,
    pub(super) refresh: &'static str,
    pub(super) prev: &'static str,
    pub(super) next: &'static str,
    language: Language,
}
impl Words {
    pub(super) fn for_language(language: Language) -> Self {
        match language {
            Language::English => Self {
                server: "Engine on server",
                connected: "Connected",
                sessions: "Sessions",
                loading: "Connecting…",
                empty: "No visible sessions",
                untitled: "Untitled session",
                pair: "Pair window",
                code: "Pairing code",
                comparison_code: "Comparison code",
                compare: "Match these digits on the server and select Read sessions.",
                refresh: "Refresh",
                prev: "Previous page",
                next: "Next page",
                language,
            },
            Language::Russian => Self {
                server: "Движок на сервере",
                connected: "Подключено",
                sessions: "Сессии",
                loading: "Подключение…",
                empty: "Нет доступных сессий",
                untitled: "Сессия без названия",
                pair: "Связать окно",
                code: "Код сопряжения",
                comparison_code: "Код сверки",
                compare: "Сверьте цифры на сервере и выберите «Читать сессии».",
                refresh: "Обновить",
                prev: "Предыдущая страница",
                next: "Следующая страница",
                language,
            },
        }
    }

    fn translated(&self, (english, russian): (&'static str, &'static str)) -> &'static str {
        match self.language {
            Language::English => english,
            Language::Russian => russian,
        }
    }
    pub(super) fn state(&self, state: navak_core::model::SessionState) -> &'static str {
        use navak_core::model::SessionState;
        self.translated(match state {
            SessionState::Asleep => ("Asleep", "Спит"),
            SessionState::Waking => ("Waking", "Пробуждается"),
            SessionState::Active => ("Active", "Работает"),
            SessionState::Idle => ("Idle", "Бездействует"),
            SessionState::Failed => ("Failed", "Сбой"),
        })
    }
    pub(super) fn error(&self, error: Problem) -> &'static str {
        let message = match error {
            Problem::PairFirst => (
                "On the engine computer, open Settings → Devices.",
                "На компьютере с движком откройте Настройки → Устройства.",
            ),
            Problem::Code => (
                "Pairing code invalid or expired.",
                "Код сопряжения недействителен или истёк.",
            ),
            Problem::Refused => ("Pairing declined.", "Сопряжение отклонено."),
            Problem::Expired => (
                "Pairing expired. Get a new code on the server.",
                "Срок сопряжения истёк. Получите новый код на сервере.",
            ),
            Problem::Revoked => (
                "Device access is no longer valid. Pair this window again.",
                "Доступ устройства недействителен. Выполните сопряжение ещё раз.",
            ),
            Problem::Rights => (
                "This window requires Read as its only permission. Check the device permissions on the server.",
                "Окну требуется единственное право «Чтение». Проверьте права устройства на сервере.",
            ),
            Problem::Offline => (
                "Server unavailable. Check the address and HTTPS connection.",
                "Сервер недоступен. Проверьте адрес и HTTPS-соединение.",
            ),
            Problem::Busy => (
                "Server busy. Try refreshing.",
                "Сервер занят. Попробуйте обновить список.",
            ),
            Problem::Protocol => (
                "Unexpected response from the server.",
                "Сервер прислал неожиданный ответ.",
            ),
            Problem::Store => (
                "Cannot read or save the device credential.",
                "Не удалось прочитать или сохранить ключ устройства.",
            ),
            Problem::Redirect => (
                "The server redirected the request. Check its HTTPS address.",
                "Сервер перенаправил запрос. Проверьте его HTTPS-адрес.",
            ),
            Problem::Changed => (
                "The device binding changed. Refresh to reconnect.",
                "Привязка устройства изменилась. Обновите подключение.",
            ),
            Problem::Forbidden => ("The server denied access.", "Сервер отказал в доступе."),
        };
        self.translated(message)
    }
}
