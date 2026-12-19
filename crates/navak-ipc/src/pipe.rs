//! The name of the engine's pipe.
//!
//! The name includes the Windows user so that two users on one machine each get
//! their own engine. `NAVAK_PIPE` overrides it; tests use that to isolate themselves.

/// Environment variable that overrides the pipe name.
pub const PIPE_ENV: &str = "NAVAK_PIPE";

/// Prefix every local pipe name has.
pub const PIPE_PREFIX: &str = r"\\.\pipe\";

/// The pipe name to use: `NAVAK_PIPE` if set, otherwise the per-user default.
pub fn pipe_name() -> String {
    match std::env::var(PIPE_ENV) {
        Ok(value) if !value.trim().is_empty() => normalize(value.trim()),
        _ => default_pipe_name(),
    }
}

/// The per-user default, `\\.\pipe\navak-<domain>-<user>`.
pub fn default_pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    format!(
        "{PIPE_PREFIX}navak-{}-{}",
        sanitize(&domain),
        sanitize(&user)
    )
}

/// Accept either a full `\\.\pipe\name` or a bare `name`.
pub fn normalize(name: &str) -> String {
    if name
        .to_ascii_lowercase()
        .starts_with(&PIPE_PREFIX.to_ascii_lowercase())
    {
        name.to_owned()
    } else {
        format!("{PIPE_PREFIX}{name}")
    }
}

// Pipe names may contain almost anything except a backslash, but user names can
// carry spaces and non-ASCII letters; a conservative alphabet keeps the name easy
// to type in tools such as `[System.IO.Directory]::GetFiles("\\.\pipe\")`.
fn sanitize(part: &str) -> String {
    let cleaned: String = part
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "unknown".to_owned()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_should_prefix_a_bare_name() {
        assert_eq!(normalize("navak-test"), r"\\.\pipe\navak-test");
    }

    #[test]
    fn normalize_should_keep_a_full_name() {
        assert_eq!(normalize(r"\\.\pipe\x"), r"\\.\pipe\x");
    }

    #[test]
    fn sanitize_should_replace_characters_outside_the_alphabet() {
        assert_eq!(sanitize("Ян Ab.1"), "___ab.1");
    }

    #[test]
    fn sanitize_should_not_return_an_empty_part() {
        assert_eq!(sanitize(""), "unknown");
    }
}
