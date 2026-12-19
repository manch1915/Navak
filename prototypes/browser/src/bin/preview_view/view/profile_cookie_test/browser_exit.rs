//! Distinguish an undelivered exit event from a browser still running after controller close.
pub(super) use browser_proto::browser_process::BrowserProcess as Browser;

use super::*;

type ExitNotice = Option<(u32, COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND, Instant)>;

pub(super) fn wait(
    browser: Browser,
    profile: Profile,
    events: &Receiver<ExitNotice>,
) -> Result<()> {
    const LIMIT: Duration = Duration::from_secs(8);
    const DIAGNOSTIC_LIMIT: Duration = Duration::from_secs(20);
    let start = Instant::now();
    let mut process_ms = None;
    let mut event_ms = None;
    let mut kind = None;
    let mut other_events = 0u32;
    let mut exceeded = false;
    loop {
        loop {
            let notice = match events.try_recv() {
                Ok(notice) => notice,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) if event_ms.is_some() => break,
                Err(TryRecvError::Disconnected) => {
                    anyhow::bail!("fixture: browser exit listener disconnected")
                }
            };
            let (pid, exit_kind, at) =
                notice.context("fixture: missing browser exit event metadata")?;
            if pid == browser.id() {
                event_ms = Some(at.saturating_duration_since(start).as_millis());
                kind = Some(exit_kind.0);
            } else {
                other_events += 1;
            }
        }
        if process_ms.is_none() && browser.exited_within(0)? {
            process_ms = Some(start.elapsed().as_millis());
        }
        let elapsed = start.elapsed();
        let complete = process_ms.is_some() && event_ms.is_some();
        if !exceeded && (complete || elapsed >= LIMIT) {
            exceeded = elapsed >= LIMIT;
            eprintln!(
                "fixture browser exit: profile={} pid={} checkpoint_ms={} within_budget={} elapsed_ms={} process_ms={process_ms:?} event_ms={event_ms:?} exit_kind={kind:?} other_events={other_events}",
                profile.name(),
                browser.id(),
                LIMIT.as_millis(),
                !exceeded,
                elapsed.as_millis(),
            );
        }
        if complete || elapsed >= DIAGNOSTIC_LIMIT {
            ensure!(
                complete
                    && !exceeded
                    && kind == Some(COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND_NORMAL.0),
                "fixture: browser exit failed: profile={} pid={} elapsed_ms={} process_ms={process_ms:?} event_ms={event_ms:?} exit_kind={kind:?} other_events={other_events} exceeded_8000ms={exceeded}",
                profile.name(),
                browser.id(),
                elapsed.as_millis(),
            );
            return Ok(());
        }
        let next = if exceeded { DIAGNOSTIC_LIMIT } else { LIMIT };
        crate::pump(next.saturating_sub(elapsed).min(Duration::from_millis(30)));
    }
}
