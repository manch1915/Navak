//! Strings of masked secrets in both languages. They reach the views
//! through [`crate::i18n::Strings::secrets`].

use navak_redact::Lang;

/// Strings of masked secrets.
#[derive(Debug)]
pub struct SecretStrings {
    /// The language of the labels put in place of secrets.
    pub lang: Lang,
    /// Tooltip of a hidden secret's label.
    pub show: &'static str,
    /// Tooltip of a shown secret: it hides on a click.
    pub hide: &'static str,
    /// The button that copies a shown secret's value.
    pub copy_value: &'static str,
    /// Said for a moment after the value was copied.
    pub copied: &'static str,
    /// Before the labels of a row's secrets.
    pub hidden: &'static str,
    /// Said in the status note when masking is switched off.
    pub off_note: &'static str,
}

/// English.
pub const SECRETS_EN: SecretStrings = SecretStrings {
    lang: Lang::En,
    show: "Show the value in this window",
    hide: "Hide the value",
    copy_value: "Copy value",
    copied: "Copied",
    hidden: "Hidden here:",
    off_note: "Secrets are not masked",
};

/// Russian.
pub const SECRETS_RU: SecretStrings = SecretStrings {
    lang: Lang::Ru,
    show: "Показать значение в этом окне",
    hide: "Скрыть значение",
    copy_value: "Копировать значение",
    copied: "Скопировано",
    hidden: "Скрыто здесь:",
    off_note: "Секреты не маскируются",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_fill_every_string_and_label_in_their_own_language() {
        for (table, lang) in [(&SECRETS_EN, Lang::En), (&SECRETS_RU, Lang::Ru)] {
            assert_eq!(table.lang, lang);
            for text in [
                table.show,
                table.hide,
                table.copy_value,
                table.copied,
                table.hidden,
                table.off_note,
            ] {
                assert!(!text.trim().is_empty());
            }
        }
    }
}
