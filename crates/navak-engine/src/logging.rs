//! The engine's log: always a daily file, plus warnings and errors on stderr
//! when it runs in the foreground.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use navak_core::logging::{LogGuard, file_subscriber};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

use crate::error::EngineError;

/// Installs the engine's logging for the whole process.
///
/// Installing fails when another subscriber is already global (an in-process
/// test that starts a second engine); logging then goes there, and that is
/// not worth failing the start over.
pub(crate) fn init(logs_dir: &Path, level: &str, mirror: bool) -> Result<LogGuard, EngineError> {
    let (subscriber, guard) =
        file_subscriber(logs_dir, "engine", level).map_err(EngineError::Logging)?;
    let mirror = mirror.then_some(StderrMirror);
    if let Err(err) = subscriber.with(rmcp_cap()).with(mirror).try_init() {
        eprintln!("navak-engine: logging goes to an existing subscriber: {err}");
    }
    Ok(guard)
}

/// Keeps the MCP library out of the engine log, whatever the configured level.
///
/// Every level of `rmcp` 3.12 can carry message content, which can be
/// anything a session read or wrote, secrets included:
///
/// - `trace` and `debug`: every request, response and SSE frame, whole.
/// - `info`: every notification received, whole ("received notification":
///   progress messages, log messages of a server, cancellation reasons), and
///   the peer's info after a handshake.
/// - `warn`: every error response sent, with its message and data ("response
///   error"), unexpected messages whole, and rejected requests' messages.
/// - `error`: transport failures, among them a preview of an upstream HTTP
///   response that did not parse ("worker quit with fatal").
///
/// So none of it is kept. What is lost is diagnostics the gateway logs in
/// its own words anyway: a server that fails to start, to answer or to list
/// its catalog is logged by `navak_mcp` with the error, URLs redacted.
///
/// The terminal parser (`vte`, `alacritty_terminal`, through the `log`
/// bridge) is kept out the same way: it logs window titles and control
/// strings read from a shell's output, which can be anything on the screen.
/// The engine logs a terminal's life itself, never its screen.
fn rmcp_cap() -> Targets {
    Targets::new()
        .with_default(LevelFilter::TRACE)
        .with_target("rmcp", LevelFilter::OFF)
        .with_target("vte", LevelFilter::OFF)
        .with_target("alacritty_terminal", LevelFilter::OFF)
}

/// Writes warnings and errors to stderr as one line each.
///
/// Its own layer rather than a second `fmt` layer: the file subscriber is an
/// opaque type, and a plain layer works on top of any subscriber.
#[derive(Debug, Clone, Copy)]
struct StderrMirror;

impl<S: Subscriber> Layer<S> for StderrMirror {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        // In `tracing`, more severe levels compare as smaller.
        if *meta.level() > Level::WARN {
            return;
        }
        let mut line = Line::default();
        event.record(&mut line);
        let _ = writeln!(
            std::io::stderr().lock(),
            "{} {}: {}{}",
            meta.level(),
            meta.target(),
            line.message,
            line.fields
        );
    }
}

/// The message and the other fields of an event, formatted for one line.
#[derive(Debug, Default)]
struct Line {
    message: String,
    fields: String,
}

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.fields, " {}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            let _ = write!(self.fields, " {}={value}", field.name());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real rmcp exchange at `trace`: a client notification whose reason is a marker, and
    /// a tool error whose message and data are markers. rmcp logs the first whole at `info`
    /// ("received notification") and the second at `warn` ("response error").
    #[test]
    fn rmcp_should_log_no_protocol_message_even_when_the_level_is_trace() {
        let dir = tempfile::tempdir().unwrap();
        let (subscriber, guard) = file_subscriber(dir.path(), "cap", "trace").unwrap();
        let subscriber = subscriber.with(rmcp_cap());

        tracing::subscriber::with_default(subscriber, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(exchange());
            tracing::debug!(target: "navak_engine", "own-debug-kept");
        });
        drop(guard);
        let text: String = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();

        assert_eq!(
            (
                text.contains("NOTE-MARKER"),
                text.contains("ERROR-MARKER"),
                text.contains("DATA-MARKER"),
                text.contains("own-debug-kept")
            ),
            (false, false, false, true),
            "{text}"
        );
    }

    /// The terminal parser logs window titles and unknown control strings it reads from a
    /// shell's output, at `trace` and `debug`; they reach the engine through the `log` bridge
    /// under their crates' names.
    #[test]
    fn the_terminal_parser_should_log_nothing_even_when_the_level_is_trace() {
        let cap = rmcp_cap();
        let kept = |target: &str| {
            [
                Level::ERROR,
                Level::WARN,
                Level::INFO,
                Level::DEBUG,
                Level::TRACE,
            ]
            .into_iter()
            .filter(|level| cap.would_enable(target, level))
            .collect::<Vec<_>>()
        };

        assert_eq!(kept("vte::ansi"), Vec::<Level>::new());
        assert_eq!(kept("alacritty_terminal::term"), Vec::<Level>::new());
        assert_eq!(kept("navak_engine::terminals").len(), 5);
    }

    /// A server whose only tool fails with markers in its error.
    struct Failing;

    impl rmcp::ServerHandler for Failing {
        fn get_info(&self) -> rmcp::model::ServerConfig {
            rmcp::model::ServerConfig::new(
                rmcp::model::ServerCapabilities::builder()
                    .enable_tools()
                    .build(),
            )
        }

        async fn call_tool(
            &self,
            _request: rmcp::model::CallToolRequestParams,
            _context: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
            Err(rmcp::ErrorData::invalid_params(
                "ERROR-MARKER",
                Some(serde_json::json!("DATA-MARKER")),
            ))
        }
    }

    async fn exchange() {
        use rmcp::ServiceExt as _;
        let (near, far) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            let running = Failing.serve(tokio::io::split(far)).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(tokio::io::split(near)).await.unwrap();
        client
            .notify_cancelled(rmcp::model::CancelledNotificationParam::new(
                Some(rmcp::model::RequestId::Number(99)),
                Some("NOTE-MARKER".into()),
            ))
            .await
            .unwrap();
        let failed = client
            .call_tool(rmcp::model::CallToolRequestParams::new("broken"))
            .await;
        assert!(failed.is_err());
        client.cancel().await.unwrap();
        server.await.unwrap();
    }

    #[test]
    fn line_should_keep_the_message_and_append_fields() {
        let captured = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let subscriber = tracing_subscriber::registry().with(Capture(captured.clone()));

        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(pipe = "p1", "already running");
        });

        assert_eq!(*captured.lock().unwrap(), "already running pipe=p1");
    }

    /// Records events the way [`StderrMirror`] formats them.
    struct Capture(std::sync::Arc<std::sync::Mutex<String>>);

    impl<S: Subscriber> Layer<S> for Capture {
        fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
            let mut line = Line::default();
            event.record(&mut line);
            *self.0.lock().unwrap() = format!("{}{}", line.message, line.fields);
        }
    }
}
