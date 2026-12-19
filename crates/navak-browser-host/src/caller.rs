//! Chromium extension origin arguments.
//!
//! Chrome and Edge pass the caller's origin (`chrome-extension://<id>/`) as the first
//! argument and, on Windows, `--parent-window=<HWND>`. The browser already refuses origins
//! missing from `allowed_origins`; the host checks again so that a manifest edited by
//! something else, or a direct start from a shell, does not reach the engine.

use thiserror::Error;

/// Why the caller was refused.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CallerError {
    /// No `chrome-extension://` origin among the arguments.
    #[error("no extension origin among the arguments")]
    MissingOrigin,
    /// An origin was passed but it is not ours.
    #[error("extension origin {0} is not allowed")]
    ForeignOrigin(String),
}

/// Returns the caller's origin if it is one of `allowed`.
///
/// The comparison is exact: the browser always passes the origin with the trailing slash,
/// the same form `allowed_origins` uses.
pub fn check_caller<S: AsRef<str>>(args: &[S], allowed: &[String]) -> Result<String, CallerError> {
    let origin = args
        .iter()
        .map(AsRef::as_ref)
        .find(|a| a.starts_with("chrome-extension://"))
        .ok_or(CallerError::MissingOrigin)?;
    if allowed.iter().any(|a| a == origin) {
        Ok(origin.to_owned())
    } else {
        Err(CallerError::ForeignOrigin(origin.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension_origin;

    #[test]
    fn our_origin_with_parent_window_is_accepted() {
        let args = [extension_origin(), "--parent-window=0".to_owned()];
        assert_eq!(
            check_caller(&args, &[extension_origin()]),
            Ok(extension_origin())
        );
    }

    #[test]
    fn foreign_origin_is_refused() {
        let args = ["chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"];
        assert_eq!(
            check_caller(&args, &[extension_origin()]),
            Err(CallerError::ForeignOrigin(
                "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/".to_owned()
            ))
        );
    }

    #[test]
    fn origin_without_trailing_slash_or_with_suffix_is_refused() {
        let ours = extension_origin();
        let no_slash = ours.trim_end_matches('/').to_owned();
        let suffixed = format!("{ours}evil");
        for bad in [no_slash, suffixed] {
            assert!(matches!(
                check_caller(&[bad], std::slice::from_ref(&ours)),
                Err(CallerError::ForeignOrigin(_))
            ));
        }
    }

    #[test]
    fn missing_origin_is_refused() {
        let none: [&str; 0] = [];
        assert_eq!(
            check_caller(&none, &[extension_origin()]),
            Err(CallerError::MissingOrigin)
        );
        // Firefox arguments do not match a Chromium extension origin.
        let firefox = ["C:\\x\\dev.navak.browser.json", "navak@example.invalid"];
        assert_eq!(
            check_caller(&firefox, &[extension_origin()]),
            Err(CallerError::MissingOrigin)
        );
    }
}
