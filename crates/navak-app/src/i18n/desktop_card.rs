//! Labels of the local desktop consent card.
use navak_core::desktop::permissions::{AccessLevel, Category};

/// Translated labels for trusted engine-provided values.
#[derive(Debug)]
pub struct Words {
    pub(crate) session: &'static str,
    pub(crate) requests: &'static str,
    pub(crate) limit: &'static str,
    pub(crate) publisher: &'static str,
    pub(crate) path: &'static str,
    pub(crate) allow: &'static str,
    pub(crate) deny: &'static str,
    pub(crate) retry: &'static str,
    pub(crate) expired: &'static str,
    levels: [&'static str; 3],
    categories: [&'static str; 5],
}
impl Words {
    pub(crate) fn level(&self, level: AccessLevel) -> &'static str {
        self.levels[match level {
            AccessLevel::View => 0,
            AccessLevel::Click => 1,
            AccessLevel::Full => 2,
        }]
    }
    pub(crate) fn category(&self, category: Category) -> Option<&'static str> {
        Some(
            self.categories[match category {
                Category::Browser => 0,
                Category::TerminalOrIde => 1,
                Category::Finance => 2,
                Category::BroadPower => 3,
                Category::Other => 4,
                Category::Forbidden => return None,
            }],
        )
    }
}
pub(super) const EN: Words = Words {
    session: "Session",
    requests: "requests",
    limit: "limit",
    publisher: "publisher unverified",
    path: "Executable path",
    allow: "Allow",
    deny: "Deny",
    retry: "Decision could not be sent. Try again.",
    expired: "Request expired. Request access again.",
    levels: ["view", "click", "full"],
    categories: [
        "Browser",
        "Terminal or IDE. A click can run a command",
        "Finance",
        "Can change files and settings",
        "Application",
    ],
};
pub(super) const RU: Words = Words {
    session: "Сессия",
    requests: "запрашивает",
    limit: "предел",
    publisher: "издатель не проверен",
    path: "Путь к программе",
    allow: "Разрешить",
    deny: "Отказать",
    retry: "Не удалось передать решение. Повторите.",
    expired: "Запрос устарел. Запросите доступ снова.",
    levels: ["просмотр", "нажатия", "полный доступ"],
    categories: [
        "Браузер",
        "Терминал или IDE. Нажатие может запустить команду",
        "Финансы",
        "Может менять файлы и настройки",
        "Приложение",
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_category_explains_what_a_click_can_do_in_both_languages() {
        assert!(
            EN.category(Category::TerminalOrIde)
                .unwrap()
                .contains("run a command")
        );
        assert!(
            RU.category(Category::TerminalOrIde)
                .unwrap()
                .contains("запустить команду")
        );
    }
}
