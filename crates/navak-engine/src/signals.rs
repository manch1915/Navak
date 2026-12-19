//! Console signals that ask the engine to stop.
//!
//! Ctrl+C, Ctrl+Break and closing the console window lead to the same
//! graceful shutdown as `engine.shutdown`. An engine started detached has no
//! console and never sees them; it stops through `engine.shutdown`, and if it
//! is killed instead, the engine-wide job takes its children down and the next
//! start's crash recovery repairs the queue.

use std::future::pending;

use tokio::signal::windows;

/// Completes when the user or the system asks this console process to stop.
pub(crate) async fn stop_requested() {
    let ctrl_c = async {
        match windows::ctrl_c() {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::debug!(%err, "Ctrl+C is not observable");
                pending::<()>().await;
            }
        }
    };
    let ctrl_break = async {
        match windows::ctrl_break() {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::debug!(%err, "Ctrl+Break is not observable");
                pending::<()>().await;
            }
        }
    };
    // Windows gives a closing console only a few seconds; whatever does not
    // finish in time is covered by the job object and crash recovery.
    let close = async {
        match windows::ctrl_close() {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::debug!(%err, "console close is not observable");
                pending::<()>().await;
            }
        }
    };
    let which = tokio::select! {
        () = ctrl_c => "Ctrl+C",
        () = ctrl_break => "Ctrl+Break",
        () = close => "console close",
    };
    tracing::info!(signal = which, "stop requested by a console signal");
}
