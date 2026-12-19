//! Names of fields whose value is a secret whatever it looks like.
//!
//! A password or a key in a structured value (`{"password": "correct horse"}`) often has no
//! shape any rule knows, and once the value is masked on its own the field name that gave it
//! away is gone. A caller that walks structured data asks [`is_secret_key`] for each field
//! name and masks the whole value under such a field, labelled [`SECRET_FIELD`].

/// Rule id of a value masked because of the field it stands under.
pub const SECRET_FIELD: &str = "secret-field";

/// Words that make a field secret on their own.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "passphrase",
    "passcode",
    "secret",
    "secrets",
    "token",
    "apikey",
    "authorization",
    "auth",
    "cookie",
    "cookies",
    "credential",
    "credentials",
    "privatekey",
    "accesskey",
    "secretkey",
    "bearer",
    "otp",
    "pin",
    "sessionid",
    "jwt",
    "accesstoken",
    "authtoken",
    "apitoken",
    "refreshtoken",
    "idtoken",
    "totp",
    "pass",
];

/// Words that make `token` a count rather than a secret (`max_token`, `token_limit`).
const COUNT_WORDS: &[&str] = &[
    "max",
    "min",
    "limit",
    "limits",
    "count",
    "counts",
    "num",
    "number",
    "budget",
    "usage",
    "used",
    "remaining",
    "total",
    "length",
    "len",
    "size",
];

/// Two words in a row that make a field secret together (`api_key`, `X-Api-Key`).
const SECRET_PAIRS: &[(&str, &str)] = &[
    ("api", "key"),
    ("access", "key"),
    ("private", "key"),
    ("secret", "key"),
    ("signing", "key"),
    ("encryption", "key"),
    ("client", "secret"),
    ("session", "id"),
    ("session", "key"),
    ("set", "cookie"),
    ("ssh", "key"),
    ("access", "token"),
    ("auth", "token"),
    ("api", "token"),
];

/// Whether the value under a field named `key` is a secret, whatever it looks like.
///
/// The name is split into words at `_`, `-`, `.`, spaces and lower-to-upper case changes
/// (`apiKey`, `X-Api-Key`, `client_secret`), and words are compared whole, so `max_tokens`
/// or `author` are not secret while `access_token` and `Authorization` are. `token` next to
/// a word of counting (`max_token`, `token_limit`) is a number, not a secret.
pub fn is_secret_key(key: &str) -> bool {
    let words = words(key);
    let counts = words
        .iter()
        .any(|word| COUNT_WORDS.contains(&word.as_str()));
    words
        .iter()
        .any(|word| SECRET_WORDS.contains(&word.as_str()) && !(counts && word == "token"))
        || words.windows(2).any(|pair| {
            SECRET_PAIRS
                .iter()
                .any(|(first, second)| pair[0] == *first && pair[1] == *second)
        })
}

/// The lower-case words of a field name.
fn words(key: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut previous_lower = false;
    for c in key.chars() {
        if !c.is_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            previous_lower = false;
            continue;
        }
        if c.is_uppercase() && previous_lower && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        previous_lower = c.is_lowercase() || c.is_ascii_digit();
        word.extend(c.to_lowercase());
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_secrets_should_be_found_in_every_usual_spelling() {
        for key in [
            "password",
            "Password",
            "PASSWORD",
            "db_password",
            "userPassword",
            "token",
            "access_token",
            "refreshToken",
            "X-Auth-Token",
            "api_key",
            "apiKey",
            "X-Api-Key",
            "apikey",
            "Authorization",
            "auth",
            "client_secret",
            "clientSecret",
            "secret",
            "private_key",
            "cookie",
            "Set-Cookie",
            "credentials",
            "session_id",
            "otp",
            "accesstoken",
            "authtoken",
            "apitoken",
            "refreshtoken",
            "ssh_key",
            "sshKey",
            "totp",
            "pass",
            "db_pass",
        ] {
            assert!(is_secret_key(key), "{key}");
        }
    }

    #[test]
    fn names_that_only_look_alike_should_not_count() {
        for key in [
            "max_tokens",
            "tokens",
            "tokenizer",
            "author",
            "authors",
            "keyboard",
            "key",
            "body",
            "to",
            "subject",
            "spinner",
            "passage",
            "monkey",
            "max_token",
            "token_limit",
            "maxToken",
            "token_count",
            "passage",
            "bypass",
            "",
        ] {
            assert!(!is_secret_key(key), "{key}");
        }
    }
}
