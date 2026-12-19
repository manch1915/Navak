//! `--measure-startup`: report when the first frame is out, then quit.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Arms a one-shot report of the first presented frame.
#[derive(Clone, Copy, Debug)]
pub struct FirstFrameProbe {
    process_start: Instant,
}

impl FirstFrameProbe {
    /// `process_start` is taken as the first statement of `main`.
    pub fn new(process_start: Instant) -> Self {
        Self { process_start }
    }

    /// The report line printed when the first frame has been presented.
    ///
    /// `unix_ns` is wall-clock time, so a launcher can subtract the kernel's
    /// process creation time and count the loader and runtime start as well.
    pub fn report_line(&self, now: Instant, unix_ns: u128) -> String {
        let in_process_ms = now.duration_since(self.process_start).as_secs_f64() * 1000.0;
        format!("FIRST_FRAME in_process_ms={in_process_ms:.1} unix_ns={unix_ns}")
    }
}

/// Wall-clock time in nanoseconds since the Unix epoch.
pub fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn report_line_has_the_measured_fields() {
        let start = Instant::now();
        let probe = FirstFrameProbe::new(start);
        let line = probe.report_line(start + Duration::from_millis(183), 42);
        assert_eq!(line, "FIRST_FRAME in_process_ms=183.0 unix_ns=42");
    }

    #[test]
    fn unix_nanos_is_after_2020() {
        assert!(unix_nanos() > 1_577_836_800_000_000_000);
    }
}
