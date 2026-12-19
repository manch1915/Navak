//! Masking values that look like secrets in text that leaves the session it came from
//! (the summary of `sessions.handoff`).
//!
//! Best effort, and on the side of masking too much: keys with known prefixes (`sk-`,
//! `ghp_`, `AKIA`…), also right after `=` or `/` (`KEY=sk-…`, `cache/eyJ…`), JSON web
//! tokens, private key blocks, Telegram bot tokens, the value after `password=`, `token:`,
//! `*_KEY=` and similar names (quoted values with escaped quotes included), `Bearer` and
//! `Basic` tokens in any letter case, the password in a URL, and long strings mixing upper
//! case, lower case and digits. Git hashes (lower-case hex) stay.
//!
//! Callers mask before they cut text to a budget: a cut can split a value into a piece
//! that no longer looks like one.

/// What a masked value becomes.
pub(crate) const MASK: &str = "[redacted]";

/// Prefixes of well-known keys and tokens; the value must go on for at least
/// [`MIN_AFTER_PREFIX`] characters.
const PREFIXES: &[&str] = &[
    "sk-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "rk_test_",
    "pk_live_",
    "whsec_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "xoxs-",
    "npm_",
    "hf_",
    "AKIA",
    "ASIA",
    "AIza",
    "ya29.",
];
const MIN_AFTER_PREFIX: usize = 12;

/// Names whose value is a secret when followed by `=` or `:`.
const SECRET_NAMES: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "access_key",
    "private_key",
    "client_secret",
    // `MY_SERVICE_KEY=…`, `stripe_key: …`.
    "_key",
    "auth",
    "credential",
    "пароль",
    "токен",
];

/// Length from which a string of mixed letters and digits counts as a key.
const LONG_TOKEN: usize = 32;

/// `text` with every value that looks like a secret replaced by [`MASK`], and how many
/// were replaced.
#[cfg(test)]
pub(crate) fn redact(text: &str) -> (String, u32) {
    with_ranges(text, Vec::new())
}

/// Masks the union of the outbound heuristics and additional spans in the original text.
pub(crate) fn with_ranges(text: &str, mut ranges: Vec<(usize, usize)>) -> (String, u32) {
    private_key_blocks(text, &mut ranges);
    tokens(text, &mut ranges);
    named_values(text, &mut ranges);
    bearer(text, &mut ranges);
    url_passwords(text, &mut ranges);
    apply(text, ranges)
}

/// Replaces the byte ranges (merged where they overlap) with [`MASK`].
fn apply(text: &str, mut ranges: Vec<(usize, usize)>) -> (String, u32) {
    if ranges.is_empty() {
        return (text.to_owned(), 0);
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for &(start, end) in &merged {
        out.push_str(text.get(at..start).unwrap_or_default());
        out.push_str(MASK);
        at = end;
    }
    out.push_str(text.get(at..).unwrap_or_default());
    (out, u32::try_from(merged.len()).unwrap_or(u32::MAX))
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '=' | '.' | '~')
}

/// Maximal runs of token characters, as byte ranges.
fn runs(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (is_token_char(c), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, text.len()));
    }
    out
}

/// Where a value may start inside a run: its start, and after each `=` or `/` in it, so
/// that `KEY=sk-…`, `x=AKIA…` and `cache/eyJ…` are looked at from the value on.
fn starts_in(text: &str, start: usize, end: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(start).chain(
        text.get(start..end)
            .unwrap_or_default()
            .match_indices(['=', '/'])
            .map(move |(i, _)| start + i + 1)
            .filter(move |&at| at < end),
    )
}

fn tokens(text: &str, ranges: &mut Vec<(usize, usize)>) {
    let runs = runs(text);
    for (index, &(start, end)) in runs.iter().enumerate() {
        // Sentence punctuation is not part of the value.
        let word = text
            .get(start..end)
            .unwrap_or_default()
            .trim_end_matches(['.', '-', '=', '~']);
        let end = start + word.len();
        if let Some(from) = starts_in(text, start, end)
            .find(|&from| looks_like_key(text.get(from..end).unwrap_or_default()))
        {
            ranges.push((from, end));
            continue;
        }
        // A Telegram bot token: digits, `:`, then a long run.
        if (6..=12).contains(&word.len())
            && word.bytes().all(|b| b.is_ascii_digit())
            && text.get(end..=end) == Some(":")
            && let Some(&(next_start, next_end)) = runs.get(index + 1)
            && next_start == end + 1
            && next_end - next_start >= 30
        {
            ranges.push((start, next_end));
        }
    }
}

fn looks_like_key(word: &str) -> bool {
    for prefix in PREFIXES {
        if let Some(rest) = word.strip_prefix(prefix)
            && rest.len() >= MIN_AFTER_PREFIX
        {
            return true;
        }
    }
    // A JSON web token: three base64url parts, the first two starting `{"`.
    if word.starts_with("eyJ") && word.matches('.').count() == 2 && word.len() >= 30 {
        return true;
    }
    word.len() >= LONG_TOKEN
        && word.bytes().any(|b| b.is_ascii_uppercase())
        && word.bytes().any(|b| b.is_ascii_lowercase())
        && word.bytes().any(|b| b.is_ascii_digit())
        && !word.contains('/')
}

/// `-----BEGIN … PRIVATE KEY-----` up to its `-----END …-----` (or the end of the text).
fn private_key_blocks(text: &str, ranges: &mut Vec<(usize, usize)>) {
    let mut from = 0;
    while let Some(found) = text.get(from..).and_then(|t| t.find("-----BEGIN ")) {
        let start = from + found;
        let header_end = text
            .get(start + 11..)
            .and_then(|t| t.find("-----"))
            .map(|i| start + 11 + i + 5);
        let Some(header_end) = header_end else { break };
        let header = text.get(start..header_end).unwrap_or_default();
        if !header.contains("PRIVATE KEY") {
            from = header_end;
            continue;
        }
        let end = text
            .get(header_end..)
            .and_then(|t| t.find("-----END "))
            .and_then(|i| {
                let at = header_end + i + 9;
                text.get(at..)
                    .and_then(|t| t.find("-----"))
                    .map(|j| at + j + 5)
            })
            .unwrap_or(text.len());
        ranges.push((start, end));
        from = end;
    }
}

/// The value after a secret's name and `=` or `:`, e.g. `password = "hunter2"`.
fn named_values(text: &str, ranges: &mut Vec<(usize, usize)>) {
    let lower = text.to_lowercase();
    // Lower-casing may change byte lengths outside ASCII; then work on the text itself
    // with ASCII-only folding, which still finds every ASCII name.
    let folded = if lower.len() == text.len() {
        lower
    } else {
        text.to_ascii_lowercase()
    };
    for name in SECRET_NAMES {
        let mut from = 0;
        while let Some(found) = folded.get(from..).and_then(|t| t.find(name)) {
            let at = from + found;
            from = at + name.len();
            // The rest of the identifier, e.g. `token_value` or `DB_PASSWORD_2`.
            let mut i = from;
            while let Some(c) = folded.get(i..).and_then(|t| t.chars().next()) {
                if c.is_alphanumeric() || c == '_' || c == '-' {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            if let Some((start, end)) = value_after(text, i) {
                ranges.push((start, end));
                from = end;
            }
        }
    }
}

/// After a name at `i`: optional quote, spaces, `=` or `:` (`:=` too), spaces, an
/// optional opening quote and the value up to the closing quote or a space.
fn value_after(text: &str, mut i: usize) -> Option<(usize, usize)> {
    let next = |i: usize| text.get(i..).and_then(|t| t.chars().next());
    if matches!(next(i), Some('"' | '\'')) {
        i += 1;
    }
    while matches!(next(i), Some(' ' | '\t')) {
        i += 1;
    }
    match next(i) {
        Some('=') => i += 1,
        Some(':') => {
            i += 1;
            if next(i) == Some('=') {
                i += 1;
            }
        }
        _ => return None,
    }
    while matches!(next(i), Some(' ' | '\t')) {
        i += 1;
    }
    let quote = match next(i) {
        Some(q @ ('"' | '\'' | '`')) => {
            i += 1;
            Some(q)
        }
        _ => None,
    };
    let start = i;
    while let Some(c) = next(i) {
        let stop = match quote {
            Some(q) => c == q || c == '\n',
            None => c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | '`' | ')' | '}'),
        };
        if stop {
            break;
        }
        i += c.len_utf8();
        // Inside quotes a backslash escapes the next character (`"ab\"cd"`): the value
        // goes on past an escaped quote.
        if quote.is_some()
            && c == '\\'
            && let Some(escaped) = next(i)
            && escaped != '\n'
        {
            i += escaped.len_utf8();
        }
    }
    let value = text.get(start..i)?;
    // `token: [redacted]` already masked, or nothing worth hiding.
    (value.chars().count() >= 4 && value != MASK).then_some((start, i))
}

/// `Bearer <token>` and `Basic <token>`, in any letter case.
fn bearer(text: &str, ranges: &mut Vec<(usize, usize)>) {
    // ASCII folding keeps every byte where it was.
    let folded = text.to_ascii_lowercase();
    for scheme in ["bearer ", "basic "] {
        let mut from = 0;
        while let Some(found) = folded.get(from..).and_then(|t| t.find(scheme)) {
            let start = from + found + scheme.len();
            let end = text.get(start..).map_or(start, |t| {
                start + t.find(|c: char| !is_token_char(c)).unwrap_or(t.len())
            });
            if end - start >= 8 {
                ranges.push((start, end));
            }
            from = end.max(start);
        }
    }
}

/// The password in `scheme://user:password@host`.
fn url_passwords(text: &str, ranges: &mut Vec<(usize, usize)>) {
    let mut from = 0;
    while let Some(found) = text.get(from..).and_then(|t| t.find("://")) {
        let start = from + found + 3;
        from = start;
        let rest = text.get(start..).unwrap_or_default();
        let authority_len = rest
            .find(|c: char| c == '/' || c.is_whitespace())
            .unwrap_or(rest.len());
        let authority = rest.get(..authority_len).unwrap_or_default();
        let Some(at) = authority.rfind('@') else {
            continue;
        };
        if let Some(colon) = authority.get(..at).and_then(|a| a.find(':'))
            && at > colon + 1
        {
            ranges.push((start + colon + 1, start + at));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_keys_should_be_masked() {
        let cases = [
            "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
            "ghp_TestOnly3TestOnly3TestOnly3TestOnly3",
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz",
            "AKIAIOSFODNN7EXAMPLE",
            // Intentionally incomplete examples at the masker's twelve-character boundary.
            "xoxb-example-only",
            "AIzaSyA1234567890abcdefghijklmnopqrstu",
            "glpat-example-only",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIzMTQxNTkifQ.7dlM36p7eaTuZ5CpSDfbVBEeZyZjgGGRte5dHtprzRo",
        ];
        for key in cases {
            let text = format!("use {key} here.");
            let (out, n) = redact(&text);
            assert!(!out.contains(key), "{key} stayed in {out}");
            assert_eq!(n, 1, "{out}");
            assert!(out.starts_with("use [redacted]"), "{out}");
            assert!(out.ends_with(" here."), "{out}");
        }
    }

    #[test]
    fn named_values_should_be_masked_whatever_the_quoting() {
        let text = "DB_PASSWORD=hunter2!x\n\"api_key\": \"abc123def456\"\ntoken: s3cr3t-v4lue\nпароль: тайна123\nclient_secret := 'q w e r'";
        let (out, n) = redact(text);
        for secret in [
            "hunter2!x",
            "abc123def456",
            "s3cr3t-v4lue",
            "тайна123",
            "q w e r",
        ] {
            assert!(!out.contains(secret), "{secret} stayed in {out}");
        }
        assert_eq!(n, 5, "{out}");
        assert!(out.contains("DB_PASSWORD=[redacted]"), "{out}");
    }

    #[test]
    fn bearer_urls_blocks_and_telegram_tokens_should_be_masked() {
        let text = "curl -H 'Authorization: Bearer abcdefgh12345678' https://bob:pa55word@example.com/x\n\
            -----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----\n\
            bot 123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsawq ok";
        let (out, _) = redact(text);
        for secret in [
            "abcdefgh12345678",
            "pa55word",
            "MIIEowIBAAKCAQEA",
            "AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsawq",
        ] {
            assert!(!out.contains(secret), "{secret} stayed in {out}");
        }
        assert!(
            out.contains("https://bob:[redacted]@example.com/x"),
            "{out}"
        );
        assert!(out.ends_with(" ok"), "{out}");
    }

    /// Each line holds one secret in a common shape; the secret must be gone whole.
    const SHAPES: &[(&str, &str)] = &[
        ("authorization: BEARER abcdefgh12345678", "abcdefgh12345678"),
        ("Authorization: bEaReR q1w2e3r4t5y6u7i8", "q1w2e3r4t5y6u7i8"),
        ("\"password\": \"ab\\\"cdefghij\\\"klmnop\"", "cdefghij"),
        ("MY_SERVICE_KEY=abcdef123456", "abcdef123456"),
        (
            "STRIPE_SECRET_KEY: rk_live_TestOnly0123",
            "rk_live_TestOnly0123",
        ),
        (
            "see /keys/sk-ant-api03-Zx9Yw8Vu7Ts6Rq5Po4Nm3Lk2Ji1Hg0FeDcBa now",
            "Zx9Yw8Vu7Ts6Rq5Po4",
        ),
        (
            "cache/eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJlLXZhbHVl",
            "eyJzdWIiOiIxIn0",
        ),
        ("x=AKIAIOSFODNN7EXAMPLE&y=1", "AKIAIOSFODNN7EXAMPLE"),
        (
            "postgres://admin:Sup3r-S3cret!@db.example.com:5432/app",
            "Sup3r-S3cret!",
        ),
        (
            "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----",
            "b3BlbnNzaC1rZXktdjEAAAAA",
        ),
        (
            "export GITHUB_TOKEN=gho_TestOnly0123456789TestOnly0123456789",
            "gho_6oCeuTL5",
        ),
    ];

    #[test]
    fn common_credential_shapes_should_be_masked_whole() {
        for (text, secret) in SHAPES {
            let (out, n) = redact(text);
            assert!(!out.contains(secret), "{secret} stayed in {out}");
            assert!(n >= 1, "{out}");
        }
    }

    #[test]
    fn ordinary_text_hashes_and_paths_should_stay() {
        let text = "Fixed the token parser in src/auth/token.rs; commit 3f2a9c1e0b8d7f6a5e4d3c2b1a0f9e8d7c6b5a49.\n\
            The password field is required. See https://example.com/a/b and C:\\Users\\me\\Projects.";
        let (out, n) = redact(text);
        assert_eq!(n, 0, "{out}");
        assert_eq!(out, text);
    }

    #[test]
    fn masking_twice_should_change_nothing() {
        let (once, _) = redact("token=abcd1234efgh and sk-proj-AAAAAAAAAAAAAAAAAAAA");
        let (twice, n) = redact(&once);
        assert_eq!(twice, once);
        assert_eq!(n, 0);
    }
}
