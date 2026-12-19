//! The guest makes a real WIT host.log call. Capture only the plugin logging target.
use super::*;
use navak_redact::{Lang, Rules, SharedKnown};
use std::sync::{Mutex, PoisonError};

struct Capture(Mutex<Vec<String>>);
static LOGS: Capture = Capture(Mutex::new(Vec::new()));

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "navak_plugin"
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(record.args().to_string());
        }
    }
    fn flush(&self) {}
}

#[test]
fn host_log_masks_live_values_before_truncation_and_omits_text_by_default() -> TestResult {
    log::set_logger(&LOGS)?;
    log::set_max_level(log::LevelFilter::Info);
    let marker = "synthetic-guest-log-marker-0123456789";
    let line = format!("{}{}", "x".repeat(244), marker);
    let call = format!(
        "(call $log (i32.const 1) (i32.const 512) (i32.const {}))",
        line.len()
    );
    let wat = include_str!("fixture.wat")
        .replace(";; test command body", &call)
        .replace(
            "(global $heap",
            &format!("(data (i32.const 512) \"{line}\") (global $heap"),
        );
    let (_dir, req) = install_signed(FIXTURE_MANIFEST, &guest_module(&wat)?)?;
    let known = SharedKnown::new();
    let live = Arc::new(LiveRedactor::new(Rules::empty(), known.clone(), Lang::En));
    let mut plugin = WasmtimeRuntime::with_redactor(live).load(&req)?;
    // Values registered after this instance started must be visible to the next log call.
    known.add([marker]);
    plugin.run_command("check", "{}")?;
    WasmtimeRuntime::default()
        .load(&req)?
        .run_command("check", "{}")?;
    let lines = LOGS.0.lock()?;
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("[fixture] xxx"));
    assert!(!lines[0].contains("synthetic"));
    assert_eq!(lines[1], "[fixture] [plugin message omitted]");
    Ok(())
}
