//! Fields the agent never types into: passwords, payment cards and one-time codes.
//!
//! Decided from the node's own attributes (`DOM.describeNode`), not from what the agent
//! says the field is.

/// `autocomplete` tokens that mark a secret field.
const SECRET_AUTOCOMPLETE: &[&str] = &["current-password", "new-password", "one-time-code"];

/// Fragments of `name` or `id` that mark a card field on pages without `autocomplete`.
const CARD_HINTS: &[&str] = &[
    "cardnumber",
    "card-number",
    "card_number",
    "ccnum",
    "cvc",
    "cvv",
    "csc",
];

/// Reads the flat `[name, value, name, value…]` attribute list of `DOM.describeNode`.
pub(crate) fn attr<'a>(attrs: &'a [String], name: &str) -> Option<&'a str> {
    attrs
        .chunks(2)
        .find(|kv| kv.first().is_some_and(|k| k.eq_ignore_ascii_case(name)))
        .and_then(|kv| kv.get(1))
        .map(String::as_str)
}

/// Why typing into this element is refused, or `None` if it is an ordinary field.
pub(crate) fn sensitive_reason(node_name: &str, attrs: &[String]) -> Option<String> {
    let lower = |s: Option<&str>| s.unwrap_or_default().to_ascii_lowercase();
    if node_name.eq_ignore_ascii_case("input") && lower(attr(attrs, "type")) == "password" {
        return Some("password field".into());
    }
    let ac = lower(attr(attrs, "autocomplete"));
    for token in ac.split_whitespace() {
        if token.starts_with("cc-") {
            return Some(format!("payment card field (autocomplete={token})"));
        }
        if SECRET_AUTOCOMPLETE.contains(&token) {
            return Some(format!("secret field (autocomplete={token})"));
        }
    }
    for key in ["name", "id"] {
        let v = lower(attr(attrs, key));
        if let Some(h) = CARD_HINTS.iter().find(|h| v.contains(*h)) {
            return Some(format!("payment card field ({key} contains {h})"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn refuses_secret_fields() {
        assert!(sensitive_reason("INPUT", &a(&["type", "PASSWORD"])).is_some());
        assert!(sensitive_reason("INPUT", &a(&["autocomplete", "billing cc-number"])).is_some());
        assert!(sensitive_reason("INPUT", &a(&["autocomplete", "one-time-code"])).is_some());
        assert!(sensitive_reason("INPUT", &a(&["autocomplete", "current-password"])).is_some());
        assert!(sensitive_reason("INPUT", &a(&["name", "card_number"])).is_some());
        assert!(sensitive_reason("INPUT", &a(&["id", "cvv2"])).is_some());
    }

    #[test]
    fn allows_ordinary_fields() {
        assert!(
            sensitive_reason("INPUT", &a(&["type", "email", "autocomplete", "email"])).is_none()
        );
        assert!(sensitive_reason("TEXTAREA", &a(&["name", "comment"])).is_none());
    }
}
