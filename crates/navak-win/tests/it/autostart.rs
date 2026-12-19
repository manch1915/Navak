//! Registry tests for `navak_win::autostart`.
//!
//! Every test writes a value with a unique throwaway name and removes it in a guard, so a
//! failing assertion leaves nothing in the `Run` key. The product's own `Navak` value is
//! never touched.

#![cfg(windows)]

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use navak_win::autostart::{command_line, disable, enable, is_enabled};

/// Removes the throwaway value when dropped, whatever the test outcome.
struct ValueGuard(String);

impl ValueGuard {
    fn unique() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let name = format!(
            "navak-win-test-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        assert!(!name.eq_ignore_ascii_case("Navak"));
        Self(name)
    }
}

impl Drop for ValueGuard {
    fn drop(&mut self) {
        let _ = disable(&self.0);
    }
}

#[test]
fn enable_should_store_quoted_command_line() {
    let value = ValueGuard::unique();
    let line = command_line(
        Path::new(r"C:\Program Files\Navak Test\navak.exe"),
        &["--background"],
    );

    enable(&value.0, &line).expect("enable");

    assert_eq!(
        is_enabled(&value.0).expect("query").as_deref(),
        Some(r#""C:\Program Files\Navak Test\navak.exe" --background"#)
    );
}

#[test]
fn enable_should_replace_earlier_command_line() {
    let value = ValueGuard::unique();
    enable(&value.0, "first.exe").expect("enable first");

    enable(&value.0, "second.exe").expect("enable second");

    assert_eq!(
        is_enabled(&value.0).expect("query").as_deref(),
        Some("second.exe")
    );
}

#[test]
fn disable_should_remove_value() {
    let value = ValueGuard::unique();
    enable(&value.0, "x.exe").expect("enable");

    disable(&value.0).expect("disable");

    assert_eq!(is_enabled(&value.0).expect("query"), None);
}

#[test]
fn disable_should_succeed_for_missing_value() {
    let value = ValueGuard::unique();

    assert!(disable(&value.0).is_ok());
}

#[test]
fn is_enabled_should_be_none_for_missing_value() {
    let value = ValueGuard::unique();

    assert_eq!(is_enabled(&value.0).expect("query"), None);
}
