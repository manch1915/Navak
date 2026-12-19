//! `navak transcript` and `navak watch`: a session's feed as the window reads
//! it, from transcript pages and from the numbered live stream with catch-up.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use navak_core::model::SessionId;
use navak_ipc::{Client, ClientError, Event, EventStream, FeedState, Resumed, StreamPosition};

use crate::args::{TranscriptArgs, WatchArgs};
use crate::commands::resolve;
use crate::engine_ctl;
use crate::format::short_id;
use crate::render::{Output, Renderer, Screen, feed_item_lines, suggestion_line};

/// How long `navak watch` keeps trying to reconnect to a restarting engine.
const RECONNECT_FOR: Duration = Duration::from_secs(30);

/// `navak transcript`: one page (or every page with `--all`), oldest first.
pub(crate) async fn transcript(client: &Client, args: TranscriptArgs) -> anyhow::Result<ExitCode> {
    let session = resolve(client, &args.id).await?;
    let started = Instant::now();
    let first = client
        .transcript(session.id.clone(), args.before.clone(), args.limit)
        .await?;
    let live = first.live.clone();
    let mut feed = FeedState::from_page(first);
    let mut pages = 1;
    while let Some(cursor) = feed.older_cursor().filter(|_| args.all).map(str::to_owned) {
        let page = client
            .transcript(session.id.clone(), Some(cursor), args.limit)
            .await?;
        feed.prepend_page(page);
        pages += 1;
    }
    let took = started.elapsed();
    if args.json {
        println!("{}", serde_json::to_string(feed.items())?);
    } else {
        for item in feed.items() {
            for line in feed_item_lines(&item.event) {
                println!("{line}");
            }
        }
    }
    eprintln!(
        "-- {} items in {pages} page(s), {} ms{}{}",
        feed.items().len(),
        took.as_millis(),
        feed.older_cursor()
            .map(|c| format!("; older: --before {c}"))
            .unwrap_or_default(),
        live.map(|p| format!("; live: --after {}:{}", p.epoch, p.seq))
            .unwrap_or_default(),
    );
    Ok(ExitCode::SUCCESS)
}

fn parse_position(text: &str) -> anyhow::Result<StreamPosition> {
    let (epoch, seq) = text
        .rsplit_once(':')
        .context("a position looks like EPOCH:SEQ, as `navak watch` prints it")?;
    Ok(StreamPosition {
        epoch: epoch.to_owned(),
        seq: seq.parse().context("SEQ must be a number")?,
    })
}

/// `navak watch`: the session's live events, numbered. After `--after` (or
/// after a dropped connection) the missed events come first; when the engine
/// no longer has them it says so and the watch continues from now.
pub(crate) async fn watch(client: Client, args: WatchArgs) -> anyhow::Result<ExitCode> {
    let session = resolve(&client, &args.id).await?;
    let id = session.id.clone();
    let mut after = args.after.as_deref().map(parse_position).transpose()?;
    let mut client = client;
    let mut renderer = Renderer::default();
    let mut screen = Screen::default();
    let mut ctrl_c = std::pin::pin!(tokio::signal::ctrl_c());
    loop {
        let mut events = client.events();
        // Held while its events are read: dropping it closes the connection.
        let (_connection, resumed, arrived) =
            resume_with_retry(client, &mut events, &id, after.clone(), reconnect).await?;
        // Events that came while the answer was awaited: the replay first.
        let mut backlog = arrived.into_iter();
        let mut position = resumed.position.clone();
        if resumed.gap {
            screen.show(Output::Line(format!(
                "-- the engine no longer has the events after {}; read them with `navak transcript {}`",
                after.as_ref().map_or_else(String::new, |p| format!("{}:{}", p.epoch, p.seq)),
                short_id(&id)
            )));
        } else if after.is_some() {
            screen.show(Output::Line(format!(
                "-- caught up: {} missed event(s)",
                resumed.replayed
            )));
        }
        // Replayed events are numbered from `after`; the answer's position is
        // the newest at the time, so track what actually arrives.
        if let Some(p) = after.as_ref().filter(|_| !resumed.gap) {
            position.seq = p.seq;
        }
        loop {
            let event = if let Some(event) = backlog.next() {
                Some(event)
            } else {
                tokio::select! {
                event = events.next() => event,
                _ = &mut ctrl_c => {
                    screen.show(Output::Line(format!(
                        "-- stopped at {}:{}; continue with --after {}:{}",
                        position.epoch, position.seq, position.epoch, position.seq
                    )));
                    return Ok(ExitCode::SUCCESS);
                }
                }
            };
            match event {
                Some(Event::SessionEvent {
                    session_id,
                    event,
                    seq,
                    ..
                }) if session_id == id => {
                    if let Some(seq) = seq {
                        if seq <= position.seq {
                            continue;
                        }
                        if seq > position.seq + 1 {
                            // The engine spends a number on every loss.
                            screen.show(Output::Line(format!(
                                "-- the engine lost events after {}:{}; read them with `navak transcript {}`",
                                position.epoch,
                                position.seq,
                                short_id(&id)
                            )));
                        }
                        position.seq = seq;
                    }
                    for output in renderer.render(&event) {
                        screen.show(output);
                    }
                }
                Some(Event::SessionPromptSuggestion {
                    session_id, text, ..
                }) if session_id == id => {
                    screen.show(Output::Line(suggestion_line(&text)));
                }
                Some(Event::SessionDeleted { session_id }) if session_id == id => {
                    screen.show(Output::Line("-- session deleted".to_owned()));
                    return Ok(ExitCode::SUCCESS);
                }
                Some(_) => {}
                None => break,
            }
        }
        screen.show(Output::Line(format!(
            "-- connection lost at {}:{}; reconnecting",
            position.epoch, position.seq
        )));
        after = Some(position);
        client = reconnect().await?;
    }
}

/// A connection `watch` can resume a session on; a seam for tests.
pub(crate) trait Resume: Sized {
    /// `events.resume`, with the events of `events` that arrived before the
    /// answer.
    async fn resume(
        &self,
        events: &mut EventStream,
        id: &SessionId,
        after: Option<StreamPosition>,
    ) -> Result<(Resumed, Vec<Event>), ClientError>;

    /// A fresh event stream of this connection.
    fn stream(&self) -> EventStream;
}

impl Resume for Client {
    async fn resume(
        &self,
        events: &mut EventStream,
        id: &SessionId,
        after: Option<StreamPosition>,
    ) -> Result<(Resumed, Vec<Event>), ClientError> {
        self.resume_events_draining(events, id.clone(), after).await
    }

    fn stream(&self) -> EventStream {
        self.events()
    }
}

/// How many times a resume lost to a dropped connection is tried again.
const RESUME_ATTEMPTS: u32 = 5;

/// Resumes after `after` on `client`; a connection lost meanwhile (the
/// engine restarting) is reconnected and the same position asked again, so
/// `watch` keeps its place instead of exiting.
async fn resume_with_retry<C: Resume>(
    mut client: C,
    events: &mut EventStream,
    id: &SessionId,
    after: Option<StreamPosition>,
    reconnect: impl AsyncFn() -> anyhow::Result<C>,
) -> anyhow::Result<(C, Resumed, Vec<Event>)> {
    let mut attempt = 1;
    loop {
        match client.resume(events, id, after.clone()).await {
            Ok((resumed, arrived)) => return Ok((client, resumed, arrived)),
            Err(ClientError::Rpc(err)) => return Err(err.into()),
            Err(err) if attempt >= RESUME_ATTEMPTS => return Err(err.into()),
            Err(err) => {
                tracing::debug!(%err, attempt, "resume lost its connection; reconnecting");
                attempt += 1;
                client = reconnect().await?;
                *events = client.stream();
            }
        }
    }
}

async fn reconnect() -> anyhow::Result<Client> {
    let started = Instant::now();
    loop {
        match engine_ctl::connect().await {
            Ok(client) => return Ok(client),
            Err(err) if started.elapsed() < RECONNECT_FOR => {
                tracing::debug!(%err, "engine not back yet");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(err) => bail!("the engine did not come back: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// Fails `failures` times with a dropped connection, then answers.
    struct Flaky<'a> {
        failures: &'a Cell<u32>,
    }

    impl Resume for Flaky<'_> {
        async fn resume(
            &self,
            _events: &mut EventStream,
            _id: &SessionId,
            after: Option<StreamPosition>,
        ) -> Result<(Resumed, Vec<Event>), ClientError> {
            if self.failures.get() > 0 {
                self.failures.set(self.failures.get() - 1);
                return Err(ClientError::Disconnected);
            }
            Ok((
                Resumed {
                    position: after.unwrap_or(StreamPosition {
                        epoch: "e".to_owned(),
                        seq: 0,
                    }),
                    replayed: 0,
                    gap: false,
                },
                Vec::new(),
            ))
        }

        fn stream(&self) -> EventStream {
            EventStream::detached()
        }
    }

    #[tokio::test]
    async fn a_connection_lost_during_resume_should_be_retried() {
        let failures = Cell::new(2);
        let reconnects = Cell::new(0);
        let mut events = EventStream::detached();
        let after = StreamPosition {
            epoch: "e".to_owned(),
            seq: 7,
        };
        let outcome = resume_with_retry(
            Flaky {
                failures: &failures,
            },
            &mut events,
            &SessionId("s".to_owned()),
            Some(after),
            async || {
                reconnects.set(reconnects.get() + 1);
                Ok(Flaky {
                    failures: &failures,
                })
            },
        )
        .await;
        let resumed = outcome.map(|(_, r, _)| r);
        assert!(
            matches!(&resumed, Ok(r) if r.position.seq == 7),
            "watch gave up: {resumed:?}"
        );
        assert_eq!(reconnects.get(), 2);
    }

    #[test]
    fn positions_should_parse_as_printed() {
        let p = parse_position("19a2b-4f0:42").unwrap();
        assert_eq!((p.epoch.as_str(), p.seq), ("19a2b-4f0", 42));
        assert!(parse_position("nope").is_err());
        assert!(parse_position("e:x").is_err());
    }
}
