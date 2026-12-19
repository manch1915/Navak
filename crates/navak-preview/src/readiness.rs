//! Waiting until the dev server answers, in three steps under one deadline.
//!
//! 1. **A line in the log.** With a `ready` pattern the line is required before anything
//!    else is tried. Without one, a line holding a local address
//!    (`http://localhost:5174/`) or "listening on port N" is a hint: its port wins over the
//!    configured one, because many servers move to the next port on their own.
//! 2. **TCP.** A connection to the loopback address on that port, tried every 250 ms.
//! 3. **HTTP.** `GET /` with any status at all; only a dead connection counts as "not yet".
//!    An `https` address stops at step 2: checking TLS would need a TLS stack for a probe.
//!
//! Past the deadline (60 s by default) the result names the step that was not reached and
//! carries the last lines of the log.

use std::net::SocketAddr;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

use crate::config::{LocalUrl, Scheme};
use crate::logbuf::{LogLine, LogSink};

/// Default overall deadline.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(60);
/// Default pause between attempts.
pub const DEFAULT_POLL: Duration = Duration::from_millis(250);
/// Log lines handed back when the server does not come up.
pub const TAIL_LINES: usize = 50;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);

/// A local address followed by a port, as dev servers print it.
static URL_IN_LOG: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)https?://(?:localhost|127\.0\.0\.1|\[::1\]|0\.0\.0\.0|[a-z0-9.-]+\.localhost):(\d{2,5})\b",
    )
    .ok()
});
/// "listening on port 3000", "Listening on :3000".
static LISTENING: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\blistening\s+(?:on\s+)?(?:port\s+)?:?(\d{2,5})\b").ok());

/// What to wait for.
#[derive(Debug, Clone)]
pub struct Probe {
    /// Where the server should answer; its port is the starting guess.
    pub url: LocalUrl,
    /// The required "ready" line, if the entry names one.
    pub ready_pattern: Option<Regex>,
    /// Overall deadline.
    pub deadline: Duration,
    /// Pause between attempts.
    pub poll: Duration,
}

/// The step the server did not get past.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The required log line never came.
    LogLine,
    /// Nothing accepted a TCP connection.
    Tcp,
    /// A connection was accepted but no HTTP answer came.
    Http,
}

/// The server is up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    /// The address that answered (its port may differ from the configured one).
    pub url: LocalUrl,
    /// Whether a "ready" or address line was seen in the log.
    pub line_seen: bool,
    /// The HTTP status of the probe; `None` for `https`.
    pub http_status: Option<u16>,
    /// How long it took.
    pub elapsed: Duration,
}

/// The server did not come up.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ReadyError {
    /// The deadline passed.
    #[error("the server did not answer within {} s (stuck at {stage:?})", waited.as_secs())]
    Timeout {
        /// How long was waited.
        waited: Duration,
        /// The step not reached.
        stage: Stage,
        /// The last lines of the log.
        tail: Vec<LogLine>,
    },
    /// The process ended first.
    #[error("the server exited before it was ready (exit code {code:?})")]
    Exited {
        /// Its exit code, if it had one.
        code: Option<i32>,
        /// The last lines of the log.
        tail: Vec<LogLine>,
    },
}

/// Waits for the server. `logs` is its log (`None` when attaching to a server Navak did not
/// start); `exited` reports `Some(code)` once the process has ended.
///
/// # Errors
///
/// [`ReadyError`] on timeout or when the process ends first.
pub async fn wait(
    probe: &Probe,
    logs: Option<&LogSink>,
    mut exited: impl FnMut() -> Option<Option<i32>>,
) -> Result<Ready, ReadyError> {
    let started = Instant::now();
    let tail = || logs.map(|l| l.tail(TAIL_LINES, false)).unwrap_or_default();
    let mut url = probe.url.clone();
    let mut last_seq = 0;
    let mut line_seen = false;
    let mut reached = if probe.ready_pattern.is_some() {
        Stage::LogLine
    } else {
        Stage::Tcp
    };
    loop {
        if let Some(logs) = logs {
            for line in logs.since(last_seq) {
                last_seq = line.seq;
                if let Some(pattern) = &probe.ready_pattern
                    && pattern.is_match(&line.text)
                {
                    line_seen = true;
                }
                if let Some(port) = port_in_line(&line.text) {
                    if probe.ready_pattern.is_none() {
                        line_seen = true;
                    }
                    url = url.with_port(port);
                }
            }
        }
        if let Some(code) = exited() {
            return Err(ReadyError::Exited { code, tail: tail() });
        }
        if line_seen || probe.ready_pattern.is_none() {
            reached = reached.max_with(Stage::Tcp);
            if let Some(stream) = connect(&url).await {
                reached = Stage::Http;
                let status = match url.scheme {
                    Scheme::Http => http_status(stream, &url).await,
                    Scheme::Https => Some(None),
                };
                if let Some(http_status) = status {
                    return Ok(Ready {
                        url,
                        line_seen,
                        http_status,
                        elapsed: started.elapsed(),
                    });
                }
            }
        }
        let waited = started.elapsed();
        if waited >= probe.deadline {
            return Err(ReadyError::Timeout {
                waited,
                stage: reached,
                tail: tail(),
            });
        }
        tokio::time::sleep(probe.poll.min(probe.deadline - waited)).await;
    }
}

/// A process exit wakes the probe even if its current poll interval is long.
#[cfg(windows)]
pub(crate) async fn wait_child(
    probe: &Probe,
    logs: &LogSink,
    mut exit: tokio::sync::watch::Receiver<crate::process::ExitState>,
) -> Result<Ready, ReadyError> {
    tokio::select! {
        biased;
        state = exit.wait_for(Option::is_some) => Err(ReadyError::Exited {
            code:state.ok().and_then(|state| (*state).flatten()), tail:logs.tail(TAIL_LINES,false),
        }),
        ready = wait(probe, Some(logs), || None) => ready,
    }
}

impl Stage {
    fn max_with(self, other: Self) -> Self {
        let rank = |stage| match stage {
            Stage::LogLine => 0,
            Stage::Tcp => 1,
            Stage::Http => 2,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }
}

/// The port a log line announces, if any.
pub fn port_in_line(text: &str) -> Option<u16> {
    [&URL_IN_LOG, &LISTENING]
        .into_iter()
        .filter_map(|re| re.as_ref())
        .find_map(|re| re.captures(text))
        .and_then(|caps| caps.get(1))
        .and_then(|port| port.as_str().parse::<u16>().ok())
        .filter(|port| *port != 0)
}

async fn connect(url: &LocalUrl) -> Option<TcpStream> {
    for ip in url.connect_ips() {
        let addr = SocketAddr::new(ip, url.port);
        if let Ok(Ok(stream)) =
            tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await
        {
            return Some(stream);
        }
    }
    None
}

/// `Some(Some(status))` for any HTTP answer, `None` when none came.
async fn http_status(mut stream: TcpStream, url: &LocalUrl) -> Option<Option<u16>> {
    let request = format!(
        "GET / HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: navak-preview\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        url.host, url.port
    );
    let exchange = async {
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut head = [0_u8; 32];
        let mut filled = 0;
        while filled < 12 {
            let n = stream.read(&mut head[filled..]).await.ok()?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        parse_status(&head[..filled])
    };
    tokio::time::timeout(HTTP_TIMEOUT, exchange)
        .await
        .ok()
        .flatten()
        .map(Some)
}

/// The status of `HTTP/1.x NNN`.
fn parse_status(head: &[u8]) -> Option<u16> {
    let text = std::str::from_utf8(head).ok()?;
    let rest = text.strip_prefix("HTTP/1.")?;
    let code = rest.get(2..5)?;
    code.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::logbuf::LogStream;

    fn sink() -> LogSink {
        let redactor = navak_redact::Redactor::new(
            navak_redact::Rules::builtin().unwrap(),
            navak_redact::KnownSecrets::default(),
            navak_redact::Lang::En,
        );
        LogSink::new(Arc::new(redactor), 100, 1 << 20, None)
    }

    fn probe(port: u16, pattern: Option<&str>, deadline: Duration) -> Probe {
        Probe {
            url: LocalUrl::localhost(port),
            ready_pattern: pattern.map(|p| Regex::new(p).unwrap()),
            deadline,
            poll: Duration::from_millis(50),
        }
    }

    /// A tiny HTTP server that answers every request with `status`.
    async fn http_server(status: u16) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf).await;
                let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\n\r\n");
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        port
    }

    #[test]
    fn ports_are_found_in_typical_lines() {
        for (line, port) in [
            ("  ➜  Local:   http://localhost:5174/", Some(5174)),
            (
                "ready - started server on 0.0.0.0:3000, url: http://localhost:3000",
                Some(3000),
            ),
            ("Listening on port 8080", Some(8080)),
            ("listening on :4000", Some(4000)),
            ("http://app.localhost:1355", Some(1355)),
            ("Port 5173 is in use, trying another one...", None),
            ("compiled in 300 ms", None),
        ] {
            assert_eq!(port_in_line(line), port, "{line}");
        }
    }

    #[test]
    fn status_lines_parse() {
        assert_eq!(parse_status(b"HTTP/1.1 404 Not Found\r\n"), Some(404));
        assert_eq!(parse_status(b"HTTP/1.0 200 OK"), Some(200));
        assert_eq!(parse_status(b"SSH-2.0-OpenSSH"), None);
    }

    #[tokio::test]
    async fn any_http_status_counts_as_ready() {
        let port = http_server(500).await;
        let ready = wait(&probe(port, None, Duration::from_secs(5)), None, || None)
            .await
            .unwrap();
        assert_eq!(ready.http_status, Some(500));
        assert_eq!(ready.url.port, port);
        assert!(!ready.line_seen);
    }

    #[tokio::test]
    async fn the_port_in_the_log_wins_over_the_configured_one() {
        let real = http_server(200).await;
        let configured = crate::port::free_port().unwrap();
        let logs = sink();
        logs.push(
            LogStream::Stdout,
            &format!("Local: http://localhost:{real}/"),
        );
        let ready = wait(
            &probe(configured, None, Duration::from_secs(5)),
            Some(&logs),
            || None,
        )
        .await
        .unwrap();
        assert_eq!(ready.url.port, real);
        assert!(ready.line_seen);
    }

    #[tokio::test]
    async fn a_required_line_holds_back_the_probe() {
        let port = http_server(200).await;
        let logs = sink();
        let err = wait(
            &probe(
                port,
                Some("compiled successfully"),
                Duration::from_millis(400),
            ),
            Some(&logs),
            || None,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ReadyError::Timeout {
                stage: Stage::LogLine,
                ..
            }
        ));
        logs.push(LogStream::Stdout, "compiled successfully");
        let ready = wait(
            &probe(port, Some("compiled successfully"), Duration::from_secs(5)),
            Some(&logs),
            || None,
        )
        .await
        .unwrap();
        assert!(ready.line_seen);
    }

    #[tokio::test]
    async fn nothing_listening_times_out_at_tcp_with_the_tail() {
        let port = crate::port::free_port().unwrap();
        let logs = sink();
        logs.push(LogStream::Stderr, "boom");
        let err = wait(
            &probe(port, None, Duration::from_millis(300)),
            Some(&logs),
            || None,
        )
        .await
        .unwrap_err();
        match err {
            ReadyError::Timeout { stage, tail, .. } => {
                assert_eq!(stage, Stage::Tcp);
                assert_eq!(tail[0].text, "boom");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_process_that_exits_ends_the_wait() {
        let port = crate::port::free_port().unwrap();
        let err = wait(&probe(port, None, Duration::from_secs(5)), None, || {
            Some(Some(3))
        })
        .await
        .unwrap_err();
        assert!(matches!(err, ReadyError::Exited { code: Some(3), .. }));
    }
}
