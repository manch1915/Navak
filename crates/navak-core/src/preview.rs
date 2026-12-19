//! Structural metadata of an element manually picked in the project preview.

mod devserver;
pub use devserver::DevserverRequest;

use serde::{Deserialize, Serialize};
mod details;
mod fragment;

/// Maximum number of picked elements an owner can attach to one message.
pub const MAX_PICKED_ELEMENTS: usize = 8;

/// Only structural information from the chosen top-level document element.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct PreviewPickedElement(PickFields);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PickFields {
    #[serde(deserialize_with = "read_tag")]
    tag: String,
    #[serde(deserialize_with = "read_selector")]
    selector: String,
    /// Attribute-free excerpt of the selected element's light-DOM contents.
    /// A trailing ellipsis means contents were omitted. Older picks have no excerpt.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_inner"
    )]
    inner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    details: Option<details::Details>,
}

impl<'de> Deserialize<'de> for PreviewPickedElement {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let fields = PickFields::deserialize(de)?;
        if fields.inner.is_some() && !fragment::layout_tag(&fields.tag) {
            return Err(serde::de::Error::custom("unexpected structural fragment"));
        }
        if fields.details.as_ref().is_some_and(|d| !d.valid()) {
            return Err(serde::de::Error::custom("invalid selected markup"));
        }
        Ok(Self(fields))
    }
}

impl PreviewPickedElement {
    /// Known HTML tag name or the neutral label `element`.
    pub fn tag(&self) -> &str {
        &self.0.tag
    }

    /// The selector verified against the document at the time of the click.
    pub fn selector(&self) -> &str {
        self.0
            .details
            .as_ref()
            .map_or(&self.0.selector, |d| &d.selector)
    }

    /// The positional selector verified by the helper independently of page-supplied names.
    pub fn structural_selector(&self) -> &str {
        &self.0.selector
    }

    /// Whether the preferred selector includes an identifier supplied by the page.
    pub fn has_named_selector(&self) -> bool {
        self.0.details.as_ref().is_some_and(|d| {
            details::selector_name(&d.selector).is_some_and(|name| !name.is_empty())
        })
    }

    /// Whether this attachment includes locally collected markup and styles.
    pub fn has_details(&self) -> bool {
        self.0.details.is_some()
    }

    /// Computed layout properties visible in the attachment preview.
    pub fn computed_styles(&self) -> Option<&[(String, String)]> {
        self.0.details.as_ref()?.computed.as_deref()
    }

    /// Drop page-supplied selector names that the owner's current masking rules classify as private.
    pub fn mask_selector(&mut self, public: impl Fn(&str) -> bool) {
        if let Some(details) = &mut self.0.details
            && !details::selector_name(&details.selector)
                .is_some_and(|s| s.is_empty() || (public(&s) && public(&details.selector)))
        {
            details.selector.clone_from(&self.0.selector);
        }
    }

    /// Reduce the attachment to the form understood through IPC 1.78.
    pub fn omit_details(&mut self) {
        self.0.details = None;
    }

    /// Child markup, including the truncation marker when present.
    pub fn inner(&self) -> Option<&str> {
        self.0.inner.as_deref()
    }

    /// Strip data a pre-1.62 desktop cannot display or consent to.
    pub fn omit_fragment(&mut self) {
        self.0.inner = None;
    }

    /// A single-line label for the composer chip.
    pub fn chip_label(&self) -> String {
        let Some(details) = &self.0.details else {
            return self
                .snippet()
                .unwrap_or_else(|| format!("<{}>", self.tag()));
        };
        if details.html.len() <= 80 {
            return details.html.clone();
        }
        format!("{}…", &details.html[..details.html.floor_char_boundary(77)])
    }

    /// The masked markup shown with the reference.
    pub fn snippet(&self) -> Option<String> {
        if let Some(details) = &self.0.details {
            return Some(details.html.clone());
        }
        let inner = self.inner()?;
        Some(if inner.ends_with('…') {
            format!("<{}>{inner}", self.tag())
        } else {
            format!("<{}>{inner}</{}>", self.tag(), self.tag())
        })
    }
}

fn read_inner<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    let inner = String::deserialize(de)?;
    let valid = inner.is_empty()
        || inner == "…"
        || inner.len() <= 19
            && inner
                .strip_prefix('<')
                .and_then(|s| s.split_once('>'))
                .is_some_and(|(tag, rest)| {
                    fragment::layout_tag(tag)
                        && (rest == "…"
                            || rest.strip_prefix("</").and_then(|s| s.strip_suffix('>'))
                                == Some(tag))
                });
    if valid {
        Ok(Some(inner))
    } else {
        Err(serde::de::Error::custom("invalid structural fragment"))
    }
}

fn read_tag<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let tag = String::deserialize(de)?;
    if fragment::known_tag(&tag).is_some() {
        Ok(tag)
    } else {
        Err(serde::de::Error::custom("invalid preview element tag"))
    }
}

fn read_selector<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let selector = String::deserialize(de)?;
    let mut parts = selector.split(" > ");
    if selector.len() <= 512
        && parts.next() == Some(":root")
        && parts.enumerate().all(|(index, part)| {
            index < 31
                && part
                    .strip_prefix(":nth-child(")
                    .and_then(|s| s.strip_suffix(')'))
                    .is_some_and(|digits| {
                        !digits.starts_with('0')
                            && digits.bytes().all(|b| b.is_ascii_digit())
                            && digits
                                .parse::<u32>()
                                .is_ok_and(|n| (1..=100_000).contains(&n))
                    })
        })
    {
        Ok(selector)
    } else {
        Err(serde::de::Error::custom("invalid structural selector"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn structural_excerpts_round_trip_without_changing_legacy_selections() {
        let legacy = json!({"tag":"main","selector":":root"});
        let pick: PreviewPickedElement = from_value(legacy.clone()).unwrap();
        assert!(pick.snippet().is_none());
        assert_eq!(to_value(pick).unwrap(), legacy);
        for (inner, expected) in [
            ("", "<main></main>"),
            ("…", "<main>…"),
            ("<p>…", "<main><p>…"),
            ("<span></span>", "<main><span></span></main>"),
        ] {
            let mut value = legacy.clone();
            value["inner"] = json!(inner);
            let pick: PreviewPickedElement = from_value(value.clone()).unwrap();
            assert_eq!(pick.snippet().as_deref(), Some(expected));
            assert_eq!(to_value(pick).unwrap(), value);
        }
        for inner in [
            "text",
            "<input>…",
            "<p class='sample'>…",
            "<p></span>",
            "<p></p><p>…",
        ] {
            let mut value = legacy.clone();
            value["inner"] = json!(inner);
            assert!(from_value::<PreviewPickedElement>(value).is_err());
        }
        assert!(
            from_value::<PreviewPickedElement>(
                json!({"tag":"input","selector":":root","inner":""})
            )
            .is_err()
        );
    }

    #[test]
    fn picked_markup_vets_escaped_identifiers_and_never_accepts_field_contents() {
        let mut json = json!({"tag":"main","selector":":root > :nth-child(1)","details":{
            "selector":r"#a\3a b","html":"<main><input type=\"password\" value=\"…\"></main>",
            "html_truncated":false,"computed":[["display","flex"]]
        }});
        let mut pick: PreviewPickedElement = from_value(json.clone()).unwrap();
        pick.mask_selector(|s| !s.contains("a:b"));
        assert_eq!(pick.selector(), ":root > :nth-child(1)");
        assert!(pick.has_details());
        for (key, invalid) in [
            ("html", json!("<main>private</main>")),
            ("html", json!("<input value=\"private\">")),
            ("html", json!("<input data-token=\"private\">")),
            ("html", json!("<x-private>…</x-private>")),
            ("selector", json!("input, textarea")),
            ("selector", json!("#[a]")),
            ("computed", json!([["content", "private"]])),
            ("computed", json!([["display", "url(private)"]])),
            ("html_truncated", json!(true)),
        ] {
            let old = std::mem::replace(&mut json["details"][key], invalid);
            assert!(
                from_value::<PreviewPickedElement>(json.clone()).is_err(),
                "{key}"
            );
            json["details"][key] = old;
        }
    }

    #[test]
    fn eight_largest_structural_picks_fit_the_existing_storage_limit() {
        let selector = format!(
            ":root{} > :nth-child(10){}",
            " > :nth-child(100000)".repeat(2),
            " > :nth-child(1)".repeat(28)
        );
        assert_eq!(selector.len(), 512);
        let pick: PreviewPickedElement = from_value(
            json!({"tag":"section", "selector":selector, "inner":"<article></article>"}),
        )
        .unwrap();
        assert!(
            serde_json::to_vec(&vec![pick; MAX_PICKED_ELEMENTS])
                .unwrap()
                .len()
                <= 4608
        );
    }
}
