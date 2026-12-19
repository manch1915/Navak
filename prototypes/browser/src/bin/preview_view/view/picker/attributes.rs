//! Skip field values at the CDP JSON boundary. The ancestry pass never retains page identifiers.
use crate::details::ATTRS;
use serde::de::{Error as _, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::fmt;

#[derive(Default)]
pub(super) struct Attributes<const NAMES: bool> {
    present: [bool; ATTRS.len()],
    pub id: Option<String>,
    pub test_id: Option<String>,
    pub classes: Option<String>,
    pub password: bool,
    pub private: bool,
}

impl<const NAMES: bool> Attributes<NAMES> {
    pub fn has(&self, key: &str) -> bool {
        ATTRS
            .iter()
            .position(|&k| k == key)
            .is_some_and(|i| self.present[i])
    }
}

impl<'de, const NAMES: bool> Deserialize<'de> for Attributes<NAMES> {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct List<const NAMES: bool>;
        impl<'de, const NAMES: bool> Visitor<'de> for List<NAMES> {
            type Value = Attributes<NAMES>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an alternating list of attribute names and values")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
                let mut attrs = Attributes::default();
                while let Some(key) = items.next_element::<String>()? {
                    attrs.private |=
                        matches!(key.as_str(), "contenteditable" | "autocomplete" | "type")
                            || key.contains("password");
                    if let Some(i) = ATTRS.iter().position(|&k| k == key) {
                        attrs.present[i] = true;
                    }
                    if NAMES && matches!(key.as_str(), "id" | "data-testid" | "class" | "type") {
                        let text = items
                            .next_element::<String>()?
                            .ok_or_else(|| A::Error::custom("missing attribute value"))?;
                        match key.as_str() {
                            "id" if text.len() <= 64 => attrs.id = Some(text),
                            "data-testid" if text.len() <= 64 => attrs.test_id = Some(text),
                            "class" if text.len() <= 128 => attrs.classes = Some(text),
                            "type" => attrs.password = text.eq_ignore_ascii_case("password"),
                            _ => {}
                        }
                    } else {
                        items
                            .next_element::<IgnoredAny>()?
                            .ok_or_else(|| A::Error::custom("missing attribute value"))?;
                    }
                }
                Ok(attrs)
            }
        }
        input.deserialize_seq(List::<NAMES>)
    }
}
