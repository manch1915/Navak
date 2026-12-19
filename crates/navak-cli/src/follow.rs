//! Watching a session through the engine: following one message's turn
//! (`new`, `send --follow`) and attaching to a session (`attach`).

use std::collections::VecDeque;
use std::future::Future;
use std::process::ExitCode;

use anyhow::bail;
use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::model::{DeliveryMode, QueueItemId, QueueStatus, Session, SessionId, SessionState};
use navak_ipc::{Client, Event, EventStream};

use crate::format::{short_id, state_name};
use crate::render::{Output, Renderer, Screen, stdin_lines, suggestion_line};

/// How following a message ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FollowEnd {
    /// A repeat returned the receipt for a previously finished entry.
    AlreadyAccepted,
    /// Its turn finished.
    Completed,
    /// Its turn was interrupted.
    Interrupted,
    /// Its turn or the session failed.
    Failed(String),
    /// The item finished, but its answer could not be observed.
    Unavailable(String),
    /// It was cancelled before it was sent.
    Cancelled,
    /// The user pressed Ctrl+C; the session keeps going.
    Detached,
}

impl FollowEnd {
    fn from_outcome(outcome: TurnOutcome) -> Self {
        match outcome {
            TurnOutcome::Completed => Self::Completed,
            TurnOutcome::Interrupted => Self::Interrupted,
            TurnOutcome::Failed => Self::Failed("the turn failed".to_owned()),
        }
    }

    pub(crate) fn exit_code(&self) -> ExitCode {
        match self {
            Self::Completed | Self::AlreadyAccepted | Self::Detached => ExitCode::SUCCESS,
            Self::Interrupted | Self::Failed(_) | Self::Unavailable(_) | Self::Cancelled => {
                ExitCode::FAILURE
            }
        }
    }
}

/// Events in arrival order, including the ones pushed ahead of a send reply.
pub(crate) struct FollowStream {
    events: EventStream,
    pending: VecDeque<(Event, usize)>,
    pending_bytes: usize,
    session: SessionId,
    seq: Option<u64>,
}

impl FollowStream {
    pub(crate) async fn subscribe(client: &Client, session: &SessionId) -> anyhow::Result<Self> {
        let events = client.events();
        let seq = if client.welcome().protocol_version.minor >= 73 {
            Some(
                client
                    .resume_events(session.clone(), None)
                    .await?
                    .position
                    .seq,
            )
        } else {
            client.subscribe(Some(session.clone())).await?;
            None
        };
        Ok(Self {
            events,
            pending: VecDeque::new(),
            pending_bytes: 0,
            session: session.clone(),
            seq,
        })
    }

    pub(crate) fn has_transitions(&self) -> bool {
        self.seq.is_some()
    }

    /// The send reply identifies the entry. Drain events while waiting so a
    /// burst before it cannot fill the IPC reader's buffer and stall the reply.
    pub(crate) async fn sending<T, E: Into<anyhow::Error>>(
        &mut self,
        send: impl Future<Output = Result<T, E>>,
    ) -> anyhow::Result<T> {
        tokio::pin!(send);
        loop {
            tokio::select! {
                biased;
                result = &mut send => return result.map_err(Into::into),
                event = self.events.next_with_frame_size() => {
                    let Some((event, size)) = event else { bail!("the engine closed the connection"); };
                    let size = size + std::mem::size_of::<Event>();
                    self.pending_bytes += size;
                    if self.pending_bytes > 2 * navak_ipc::DEFAULT_MAX_FRAME_BYTES {
                        bail!("too much output before the send receipt; check the queue before retrying");
                    }
                    self.pending.push_back((event, size));
                }
            }
        }
    }

    async fn next(&mut self) -> anyhow::Result<Event> {
        let event = match self.pending.pop_front() {
            Some((event, size)) => {
                self.pending_bytes -= size;
                event
            }
            None => self
                .events
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("the engine closed the connection"))?,
        };
        if let Some(seq) = &mut self.seq {
            match &event {
                Event::SessionEvent {
                    session_id,
                    seq: next,
                    ..
                } if session_id == &self.session => {
                    *seq += 1;
                    if *next != Some(*seq) {
                        bail!("missed events in the session being followed");
                    }
                }
                Event::EngineNotice {
                    missed_session_events: true,
                    ..
                } => bail!("the engine missed events in the session being followed"),
                Event::Unknown(raw)
                    if matches!(raw.event.as_str(), "session.event" | "queue.changed")
                        && raw
                            .data
                            .get("session_id")
                            .and_then(serde_json::Value::as_str)
                            == Some(self.session.0.as_str()) =>
                {
                    bail!("could not read an event in the session being followed");
                }
                _ => {}
            }
        }
        Ok(event)
    }
}

/// Correlates the ordered events of one session with a single send receipt.
struct FollowedItem {
    id: QueueItemId,
    accepted: bool,
    rendering: bool,
    end: Option<FollowEnd>,
}

impl FollowedItem {
    fn new(id: QueueItemId, already_accepted: bool) -> Self {
        Self {
            id,
            accepted: already_accepted,
            rendering: false,
            end: None,
        }
    }

    fn observe(&mut self, event: &Event) {
        if self.end.is_some() {
            return;
        }
        self.end = match event {
            Event::QueueChanged {
                transition: Some(change),
                ..
            } if change.id == self.id => {
                self.accepted = true;
                match change.status {
                    QueueStatus::Queued => {
                        self.rendering = false;
                        None
                    }
                    QueueStatus::Sending => {
                        self.rendering |= change.answer_starts;
                        None
                    }
                    QueueStatus::Cancelled => Some(FollowEnd::Cancelled),
                    QueueStatus::Interrupted => Some(FollowEnd::Interrupted),
                    QueueStatus::Done if change.outcome == Some(TurnOutcome::Interrupted) => {
                        Some(FollowEnd::Interrupted)
                    }
                    QueueStatus::Done if !self.rendering => Some(FollowEnd::Unavailable(format!(
                        "message #{} ended before its answer could be followed",
                        self.id.0
                    ))),
                    // The acknowledgment can precede the agent's final output.
                    QueueStatus::Done => None,
                }
            }
            Event::SessionEvent {
                event: AgentEvent::TurnCompleted(summary),
                ..
            } if self.rendering => Some(FollowEnd::from_outcome(summary.outcome)),
            Event::SessionState {
                state: SessionState::Failed,
                last_error,
                ..
            } if self.accepted => Some(FollowEnd::Failed(
                last_error
                    .clone()
                    .unwrap_or_else(|| "the session failed".to_owned()),
            )),
            Event::SessionDeleted { .. } => {
                Some(FollowEnd::Failed("the session was deleted".to_owned()))
            }
            _ => None,
        }
    }
}

pub(crate) async fn follow_transitions(
    events: &mut FollowStream,
    session: &SessionId,
    id: QueueItemId,
    already_accepted: bool,
) -> anyhow::Result<FollowEnd> {
    let mut item = FollowedItem::new(id, already_accepted);
    let mut renderer = Renderer::default();
    let mut screen = Screen::default();
    let mut ctrl_c = std::pin::pin!(tokio::signal::ctrl_c());
    loop {
        let event = tokio::select! {
            event = events.next() => event?,
            _ = &mut ctrl_c => {
                screen.show(Output::Line("-- detached; the session keeps running".to_owned()));
                return Ok(FollowEnd::Detached);
            }
        };
        if event.session_id() != Some(session) {
            continue;
        }
        if item.rendering
            && let Event::SessionEvent { event, .. } = &event
        {
            for output in renderer.render(event) {
                screen.show(output);
            }
        }
        item.observe(&event);
        if let Some(end) = item.end {
            return Ok(end);
        }
    }
}

/// Prints the answer to message `item` as it streams, until its turn ends.
///
/// Turns of messages queued before it are not shown: rendering starts when
/// the item is handed to the agent, which the engine announces before the
/// agent sees the text, so every event of its turn comes after.
pub(crate) async fn follow_item(
    client: &Client,
    events: &mut FollowStream,
    session: &SessionId,
    item: QueueItemId,
    already_accepted: bool,
) -> anyhow::Result<FollowEnd> {
    let mut renderer = Renderer::default();
    let mut screen = Screen::default();
    let mut rendering = false;
    let initial = observe_item(client, session, item).await?;
    if let Some(end) = initial.update(&mut rendering, already_accepted)
        && already_accepted
    {
        return Ok(end);
    }
    let mut ctrl_c = std::pin::pin!(tokio::signal::ctrl_c());
    loop {
        let event = tokio::select! {
            event = events.next() => event?,
            _ = &mut ctrl_c => {
                screen.show(Output::Line(
                    "-- detached; the session keeps running".to_owned(),
                ));
                return Ok(FollowEnd::Detached);
            }
        };
        match event {
            Event::SessionEvent {
                session_id, event, ..
            } if &session_id == session => {
                if !rendering {
                    continue;
                }
                let outcome = match &event {
                    AgentEvent::TurnCompleted(summary) => Some(summary.outcome),
                    _ => None,
                };
                for output in renderer.render(&event) {
                    screen.show(output);
                }
                if let Some(outcome) = outcome {
                    return Ok(FollowEnd::from_outcome(outcome));
                }
            }
            Event::QueueChanged { session_id, .. } if &session_id == session => {
                let row = observe_item(client, session, item).await?;
                if let Some(end) = row.update(&mut rendering, already_accepted) {
                    return Ok(end);
                }
            }
            Event::SessionState {
                session_id,
                state: SessionState::Failed,
                last_error,
                ..
            } if &session_id == session => {
                let reason = last_error.unwrap_or_else(|| "the session failed".to_owned());
                screen.show(Output::Line(format!("-- failed: {reason}")));
                return Ok(FollowEnd::Failed(reason));
            }
            _ => {}
        }
    }
}

/// The state read now can be newer than a notification still in the event stream.
struct QueueObservation {
    status: QueueStatus,
    delivery: DeliveryMode,
    only_item: bool,
}

impl QueueObservation {
    fn update(&self, rendering: &mut bool, already_accepted: bool) -> Option<FollowEnd> {
        match self.status {
            QueueStatus::Queued => {}
            QueueStatus::Sending => *rendering = true,
            QueueStatus::Done
                if !already_accepted
                    && self.delivery == DeliveryMode::AfterTurn
                    && (*rendering || self.only_item) =>
            {
                // A normal turn publishes its final event before marking the row done.
                // Consume the subscribed output even when the queue read won the race.
                *rendering = true;
            }
            QueueStatus::Done => return Some(FollowEnd::Completed),
            QueueStatus::Interrupted => return Some(FollowEnd::Interrupted),
            QueueStatus::Cancelled => return Some(FollowEnd::Cancelled),
        }
        None
    }
}

async fn observe_item(
    client: &Client,
    session: &SessionId,
    item: QueueItemId,
) -> anyhow::Result<QueueObservation> {
    let queue = client.queue(session.clone()).await?;
    match queue.iter().find(|i| i.id == item) {
        Some(found) => Ok(QueueObservation {
            status: found.status,
            delivery: found.delivery,
            only_item: queue.len() == 1,
        }),
        None => bail!("message #{} disappeared from the queue", item.0),
    }
}

/// `navak attach`: prints everything the session does; stdin lines are sent
/// as messages. Ctrl+C detaches (or interrupts a running turn, when asked).
/// At the end of input it waits for the last message it sent, then detaches.
pub(crate) async fn attach(
    client: &Client,
    session: Session,
    interrupt_on_ctrl_c: bool,
) -> anyhow::Result<ExitCode> {
    let id = session.id.clone();
    let mut events = FollowStream::subscribe(client, &id).await?;
    let exact = events.has_transitions();
    let ctrl_c_help = if interrupt_on_ctrl_c {
        "Ctrl+C interrupts a running turn, or detaches when none runs"
    } else {
        "Ctrl+C detaches, the session keeps running"
    };
    println!(
        "attached to {} \"{}\" ({}); type a message and press Enter; {ctrl_c_help}",
        short_id(&id),
        session.title,
        state_name(session.state)
    );
    let mut renderer = Renderer::default();
    let mut screen = Screen::default();
    let mut lines = stdin_lines();
    let mut input_open = true;
    let mut last_sent: Option<FollowedItem> = None;
    let mut saw_end_since_send = false;
    let mut turn_running = session.state == SessionState::Active;
    loop {
        tokio::select! {
            event = events.next() => {
                let event = event?;
                if event.session_id() == Some(&id)
                    && let Some(item) = &mut last_sent
                    && (exact || item.rendering)
                {
                    item.observe(&event);
                }
                match event {
                    Event::SessionEvent { session_id, event, .. } if session_id == id => {
                        match &event {
                            AgentEvent::SessionStarted(_) => turn_running = true,
                            AgentEvent::TurnCompleted(_) => {
                                turn_running = false;
                                saw_end_since_send = true;
                            }
                            _ => {}
                        }
                        for output in renderer.render(&event) {
                            screen.show(output);
                        }
                    }
                    Event::SessionPromptSuggestion {
                        session_id, text, ..
                    } if session_id == id => {
                        screen.show(Output::Line(suggestion_line(&text)));
                    }
                    Event::SessionState { session_id, state, last_error, .. } if session_id == id => {
                        turn_running = state == SessionState::Active;
                        if matches!(state, SessionState::Asleep | SessionState::Failed) {
                            let reason = last_error.map(|e| format!(": {e}")).unwrap_or_default();
                            screen.show(Output::Line(format!("-- session {}{reason}", state_name(state))));
                        }
                    }
                    Event::QueueChanged { session_id, .. } if session_id == id && !input_open && !exact => {
                        if let Some(item) = &mut last_sent {
                            legacy_attach_eof(client, &id, item, saw_end_since_send).await?;
                        }
                    }
                    Event::SessionDeleted { session_id } if session_id == id => {
                        screen.show(Output::Line("-- session deleted".to_owned()));
                        return Ok(ExitCode::SUCCESS);
                    }
                    _ => {}
                }
            }
            line = lines.recv(), if input_open => match line {
                Some(text) if !text.trim().is_empty() => {
                    let item = events.sending(client.send(id.clone(), text, false)).await?;
                    last_sent = Some(FollowedItem::new(item.id, false));
                    saw_end_since_send = false;
                }
                Some(_) => {}
                None => {
                    input_open = false;
                    if !exact && let Some(item) = &mut last_sent {
                        legacy_attach_eof(client, &id, item, saw_end_since_send).await?;
                    }
                }
            },
            _ = tokio::signal::ctrl_c() => {
                if interrupt_on_ctrl_c && turn_running {
                    client.interrupt(id.clone()).await?;
                    screen.show(Output::Line("-- interrupt sent".to_owned()));
                } else {
                    screen.show(Output::Line("-- detached; the session keeps running".to_owned()));
                    return Ok(ExitCode::SUCCESS);
                }
            }
        }
        if !input_open && let Some(end) = last_sent.as_ref().and_then(|item| item.end.as_ref()) {
            if let FollowEnd::Unavailable(reason) = end {
                bail!("{reason}");
            }
            return Ok(ExitCode::SUCCESS);
        }
    }
}

/// A legacy queue snapshot can race the buffered answer to a first ordinary send.
async fn legacy_attach_eof(
    client: &Client,
    session: &SessionId,
    item: &mut FollowedItem,
    saw_end: bool,
) -> anyhow::Result<()> {
    let row = observe_item(client, session, item.id).await?;
    match row.status {
        QueueStatus::Queued | QueueStatus::Sending => {}
        QueueStatus::Done
            if row.only_item && row.delivery == DeliveryMode::AfterTurn && !saw_end =>
        {
            item.rendering = true;
        }
        _ => item.end = Some(FollowEnd::Completed),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_done_row_does_not_end_a_subscribed_first_or_already_streaming_turn() {
        for (only_item, mut rendering) in [(true, false), (false, true)] {
            let row = QueueObservation {
                status: QueueStatus::Done,
                delivery: DeliveryMode::AfterTurn,
                only_item,
            };
            assert_eq!(row.update(&mut rendering, false), None);
            assert!(rendering);
        }
    }

    #[test]
    fn terminal_retries_and_steered_messages_need_no_new_turn_end() {
        for (delivery, accepted) in [
            (DeliveryMode::AfterTurn, true),
            (DeliveryMode::Steer, false),
        ] {
            let row = QueueObservation {
                status: QueueStatus::Done,
                delivery,
                only_item: true,
            };
            let mut rendering = false;
            assert_eq!(
                row.update(&mut rendering, accepted),
                Some(FollowEnd::Completed)
            );
        }
    }
}
