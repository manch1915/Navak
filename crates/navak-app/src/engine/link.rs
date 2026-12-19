//! The bridge thread: one tokio runtime, a retry loop around one connection
//! life cycle.

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use navak_core::model::{ProjectId, SummaryOrder};
use navak_ipc::{Client, ClientConfig, ClientError, Event, ListSummaries, SummaryView};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::actions::RequestId;
use super::actions::{self, ActionError, ActionRequest};
use super::drain::Drain;
use super::feed::{self, FeedQueue};
use super::panels::{self as panel_ops, PANEL_CALLS_IN_FLIGHT, PanelReply, PanelRequest};
use super::queue::{self as queue_ops, QueueRequest};
use super::retry::{Backoff, Display, Outage};
use super::summaries::{EventAction, PAGE_LIMIT, SummarySync};
use super::switches::{self as switch_ops, SwitchRequest};
use super::{Command, FeedInbox, Jitter, Launcher, LinkState, Options, UnavailableReason, Update};

/// Entry point of the bridge thread.
pub(super) fn run_thread(
    options: Options,
    commands: mpsc::Receiver<Command>,
    inbox: Arc<FeedInbox>,
    updates: mpsc::Sender<Update>,
) {
    // A current-thread runtime: the bridge does one thing at a time, and a
    // single thread keeps the window process small.
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "cannot start the engine bridge runtime");
            // Not inside a runtime here, so blocking is allowed; a closed
            // window simply makes this fail.
            let _ = updates.blocking_send(Update::State(LinkState::Unavailable(
                UnavailableReason::Failed,
            )));
            return;
        }
    };
    let display = Display {
        show_after: options.show_outage_after,
        launch_grace: options.launch_grace,
        can_launch: options.launcher.is_some(),
    };
    let mut link = Link {
        client_config: options.client,
        dictation: options.dictation,
        backoff: Backoff::new(
            options.backoff_base,
            options.backoff_cap,
            options.stable_after,
        ),
        jitter: options.jitter,
        launcher: options.launcher,
        display,
        controls: Controls {
            commands,
            inbox,
            subscribe_all: false,
            follow_engine: false,
            follow_summaries: false,
            actions: VecDeque::new(),
            feed: FeedQueue::default(),
            queue: VecDeque::new(),
            follow_requests: false,
            read_requests: false,
            switches: VecDeque::new(),
            next_order: 0,
            panel: VecDeque::new(),
        },
        updates,
        drain: Drain::default(),
        shown: None,
        ever_connected: false,
        summaries: SummarySync::default(),
        known_projects: HashSet::new(),
        panel_tasks: tokio::task::JoinSet::new(),
        panel_in_flight: HashSet::new(),
    };
    runtime.block_on(link.run());
    // Client tasks are aborted by now; do not wait for anything else.
    runtime.shutdown_background();
}

/// Whether the bridge keeps going.
#[derive(Debug, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

/// The command side of the bridge, kept apart from `updates` so both can be
/// borrowed at once.
struct Controls {
    commands: mpsc::Receiver<Command>,
    /// Feed requests, which never wait for room in `commands`.
    inbox: Arc<FeedInbox>,
    /// The window wants every session's events; survives reconnections.
    subscribe_all: bool,
    /// The window wants the engine-wide events; survives reconnections.
    follow_engine: bool,
    /// The window wants its session list kept current; survives
    /// reconnections.
    follow_summaries: bool,
    /// Actions waiting for the connection loop, oldest first, each with
    /// the order it came in ([`Controls::stamp`]).
    actions: VecDeque<(u64, ActionRequest)>,
    /// Feed jobs of the newest ticket.
    feed: FeedQueue,
    /// Queue operations waiting for the connection loop, oldest first.
    queue: VecDeque<QueueRequest>,
    /// The window wants the open requests on every connection.
    follow_requests: bool,
    /// The open requests are to be read on this connection.
    read_requests: bool,
    /// Operations of the switches waiting for the connection loop, oldest
    /// first, each with the order it came in.
    switches: VecDeque<(u64, SwitchRequest)>,
    /// The order of the next action or switch operation: a settings change
    /// asked for before a message must reach the engine before it, though
    /// the two wait in queues of their own.
    next_order: u64,
    /// Calls of the side panels waiting for a free place among those in
    /// flight, oldest first.
    panel: VecDeque<PanelRequest>,
}

impl Controls {
    /// Whether work waits that the connection loop runs before it sleeps:
    /// commands taken in while a call ran (an action that came during the
    /// list read, say) must not wait for the next command or event.
    fn has_work(&self) -> bool {
        !self.actions.is_empty()
            || !self.queue.is_empty()
            || self.feed.has_work()
            || self.read_requests
            || !self.switches.is_empty()
    }

    /// The next command: a waiting feed request first. `None` when the
    /// window is gone. Cancel-safe.
    async fn recv(&mut self) -> Option<Command> {
        loop {
            if let Some(command) = self.inbox.take() {
                return Some(command);
            }
            tokio::select! {
                biased;
                command = self.commands.recv() => return command,
                () = self.inbox.wait() => {}
            }
        }
    }

    /// Applies a received command. A closed channel means the window is gone.
    fn apply(&mut self, command: Option<Command>) -> Flow {
        match command {
            Some(Command::SubscribeAll) => {
                self.subscribe_all = true;
                Flow::Continue
            }
            Some(Command::FollowSummaries) => {
                self.follow_summaries = true;
                Flow::Continue
            }
            Some(Command::FollowEngine) => {
                self.follow_engine = true;
                Flow::Continue
            }
            Some(Command::Act(request)) => {
                let order = self.stamp();
                self.actions.push_back((order, request));
                Flow::Continue
            }
            Some(Command::Feed { ticket, job }) => {
                self.feed.push(ticket, job);
                Flow::Continue
            }
            Some(Command::CloseFeed(ticket)) => {
                self.feed.close(ticket);
                Flow::Continue
            }
            Some(Command::Queue(request)) => {
                self.queue.push_back(request);
                Flow::Continue
            }
            Some(Command::FollowRequests) => {
                self.follow_requests = true;
                self.read_requests = true;
                Flow::Continue
            }
            Some(Command::ReadRequests) => {
                self.read_requests = true;
                Flow::Continue
            }
            Some(Command::Switches(request)) => {
                let order = self.stamp();
                self.switches.push_back((order, request));
                Flow::Continue
            }
            Some(Command::Panel(request)) => {
                self.panel.push_back(request);
                Flow::Continue
            }
            Some(Command::Stop) | None => Flow::Stop,
        }
    }

    fn stamp(&mut self) -> u64 {
        self.next_order += 1;
        self.next_order
    }

    /// The oldest waiting action, unless a switch operation came before it.
    fn next_action(&mut self) -> Option<ActionRequest> {
        let (order, _) = self.actions.front()?;
        if self
            .switches
            .front()
            .is_some_and(|(older, _)| older < order)
        {
            return None;
        }
        self.actions.pop_front().map(|(_, request)| request)
    }

    /// The oldest waiting switch operation, unless an action came before it.
    fn next_switch(&mut self) -> Option<SwitchRequest> {
        let (order, _) = self.switches.front()?;
        if self.actions.front().is_some_and(|(older, _)| older < order) {
            return None;
        }
        self.switches.pop_front().map(|(_, request)| request)
    }

    /// Drives `work` while still obeying commands, so a stop never waits for a
    /// connect timeout, a slow call, a pause or a full window queue.
    ///
    /// Returns `None` when the bridge must stop. `work` must be cancel-safe:
    /// on stop it is dropped mid-flight.
    async fn interruptible<F: Future>(&mut self, work: F) -> Option<F::Output> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                command = self.recv() => {
                    if self.apply(command) == Flow::Stop {
                        return None;
                    }
                }
                output = &mut work => return Some(output),
            }
        }
    }
}

/// Why a step of following the session list did not finish.
#[derive(Debug)]
enum Halt {
    /// Asked to stop, or the window went away.
    Stop,
    /// A call failed.
    Failed(ClientError),
}

/// How one connection's life ended.
#[derive(Debug)]
enum End {
    /// Asked to stop, or the window went away.
    Stopped,
    /// The connection could not be made.
    Failed(UnavailableReason),
    /// An established connection closed after `lived`.
    Lost { lived: Duration },
}

struct Link {
    client_config: ClientConfig,
    dictation: super::DictationInput,
    backoff: Backoff,
    jitter: Jitter,
    launcher: Option<Launcher>,
    display: Display,
    controls: Controls,
    updates: mpsc::Sender<Update>,
    /// The connection's events, with those read while a call waited.
    drain: Drain,
    /// The last state handed to the window, so nothing is repeated.
    shown: Option<LinkState>,
    /// A connection succeeded before, so a new one follows a gap.
    ever_connected: bool,
    /// Where the window's session list stands.
    summaries: SummarySync,
    /// Projects whose names the window has, so a row naming another one
    /// makes the bridge read the projects again.
    known_projects: HashSet<ProjectId>,
    /// Calls of the side panels under way on this connection: each its own
    /// task, so a restart of minutes stops nothing else.
    panel_tasks: tokio::task::JoinSet<(RequestId, Result<PanelReply, ActionError>)>,
    /// The requests of `panel_tasks`, to answer when the link breaks.
    panel_in_flight: HashSet<RequestId>,
}

impl Link {
    /// Retries [`Link::connection`] until told to stop. Every attempt, failed
    /// or not, is followed by a pause from the back-off.
    async fn run(&mut self) {
        if self.show(LinkState::Connecting).await == Flow::Stop {
            return;
        }
        let mut outage = Outage::at_start(Instant::now());
        loop {
            match self.connection(&mut outage).await {
                End::Stopped => return,
                End::Lost { lived } => {
                    self.backoff.connection_ended(lived);
                    outage = Outage::after_loss(Instant::now());
                }
                End::Failed(reason) => {
                    outage.record_failure(reason);
                    if outage.should_launch(reason, &self.display) {
                        self.launch(&mut outage);
                    }
                }
            }
            if self.end_panel_calls().await == Flow::Stop {
                return;
            }
            if self.refuse_actions().await == Flow::Stop {
                return;
            }
            if self.refresh(&mut outage).await == Flow::Stop {
                return;
            }
            let ceiling = self.backoff.next_ceiling();
            let pause = (self.jitter)(ceiling);
            if self.pause(pause, &mut outage).await == Flow::Stop {
                return;
            }
        }
    }

    /// The whole life of one connection: connect, subscribe, forward events
    /// until it ends. A success ends `outage`.
    async fn connection(&mut self, outage: &mut Outage) -> End {
        let config = self.client_config.clone();
        let client = match self
            .controls
            .interruptible(Client::connect_with(config))
            .await
        {
            None => return End::Stopped,
            // Shared with the panels' calls, which run as tasks of their own.
            Some(Ok(client)) => Arc::new(client),
            Some(Err(error)) => return End::Failed(classify("connect", &error)),
        };
        let connected_at = Instant::now();
        if self.refuse_earlier_answers().await == Flow::Stop {
            return End::Stopped;
        }
        self.controls.feed.connection_lost();
        // The outage is over; a fresh one starts if this connection drops.
        *outage = Outage::after_loss(connected_at);
        // Take the stream before subscribing so no event slips between them.
        self.drain = Drain::new(client.events());
        // The panels know whether events replace their reads before they
        // read anything on this connection.
        let mut engine_asked = false;
        if self.controls.follow_engine {
            engine_asked = true;
            match self.follow_engine(&client).await {
                Ok(()) => {}
                Err(Halt::Stop) => return End::Stopped,
                Err(Halt::Failed(error)) => {
                    tracing::warn!(%error, "lost the engine connection");
                    return End::Lost {
                        lived: connected_at.elapsed(),
                    };
                }
            }
        }
        let connected = LinkState::Connected {
            engine_version: client.welcome().engine_version.clone(),
        };
        if self.show(connected).await == Flow::Stop {
            return End::Stopped;
        }
        if std::mem::replace(&mut self.ever_connected, true)
            && self.deliver(Update::Gap).await == Flow::Stop
        {
            return End::Stopped;
        }
        // The input token follows Gap on the same update channel. Until the
        // window consumes it, its old token cannot reach this connection.
        let _voice_connection = if self.dictation.allows(&client.welcome().engine_version) {
            let (connection, token) = super::dictation::Connection::bind(&client, &self.updates);
            if self.deliver(Update::DictationReady(token)).await == Flow::Stop {
                return End::Stopped;
            }
            Some(connection)
        } else {
            None
        };
        let lost = |error: Option<&ClientError>| {
            match error {
                Some(error) => tracing::warn!(%error, "lost the engine connection"),
                None => tracing::warn!("the engine closed the connection"),
            }
            End::Lost {
                lived: connected_at.elapsed(),
            }
        };

        if self.controls.follow_requests {
            self.controls.read_requests = true;
        }
        let mut card_tick = tokio::time::interval(std::time::Duration::from_secs(2));
        card_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut read_cards = client.welcome().protocol_version.minor >= navak_ipc::CARD_MINOR;
        let mut stop_tick = tokio::time::interval(std::time::Duration::from_secs(2));
        stop_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut read_stop = client.welcome().protocol_version.minor >= 71;
        let mut shown_stop = None;
        let mut shown_card = None;
        let mut subscribed = false;
        // Whether this connection follows the list; also set when the engine
        // refused, so a refusal is not retried on every event.
        let mut following = false;
        loop {
            if self.controls.subscribe_all && !subscribed {
                match self.call(client.subscribe(None)).await {
                    None => return End::Stopped,
                    Some(Ok(())) => subscribed = true,
                    Some(Err(error)) => return lost(Some(&error)),
                }
            }
            if self.controls.follow_engine && !engine_asked {
                engine_asked = true;
                match self.follow_engine(&client).await {
                    Ok(()) => {}
                    Err(Halt::Stop) => return End::Stopped,
                    Err(Halt::Failed(error)) => return lost(Some(&error)),
                }
            }
            if self.controls.follow_summaries && !following {
                following = true;
                match self.start_following(&client).await {
                    Ok(()) => {}
                    Err(Halt::Stop) => return End::Stopped,
                    Err(Halt::Failed(error)) => {
                        if let Some(error) = refusal(error) {
                            return lost(Some(&error));
                        }
                    }
                }
            }
            match self.run_actions(&client).await {
                Ok(()) => {}
                Err(Halt::Stop) => return End::Stopped,
                Err(Halt::Failed(error)) => return lost(Some(&error)),
            }
            match self.run_queue(&client).await {
                Ok(()) => {}
                Err(Halt::Stop) => return End::Stopped,
                Err(Halt::Failed(error)) => return lost(Some(&error)),
            }
            match self.run_switches(&client).await {
                Ok(()) => {}
                Err(Halt::Stop) => return End::Stopped,
                Err(Halt::Failed(error)) => return lost(Some(&error)),
            }
            match self.run_feed(&client).await {
                Ok(()) => {}
                Err(Halt::Stop) => return End::Stopped,
                Err(Halt::Failed(error)) => return lost(Some(&error)),
            }
            match self.read_requests(&client).await {
                Ok(()) => {}
                Err(Halt::Stop) => return End::Stopped,
                Err(Halt::Failed(error)) => return lost(Some(&error)),
            }
            self.start_panel_calls(&client);
            if self.controls.has_work() {
                continue;
            }
            tokio::select! {
                biased;
                command = self.controls.recv() => {
                    if self.controls.apply(command) == Flow::Stop {
                        return End::Stopped;
                    }
                }
                Some(joined) = self.panel_tasks.join_next(), if !self.panel_tasks.is_empty() => {
                    if self.panel_call_done(joined).await == Flow::Stop {
                        return End::Stopped;
                    }
                }
                _ = stop_tick.tick(), if read_stop && self.controls.follow_engine => {
                    match self.call(client.browser_status()).await {
                        Some(Ok(state)) if shown_stop.as_ref() != Some(&state) => {
                            shown_stop = Some(state.clone());
                            if self.deliver(Update::BrowserStatus(Some(state))).await == Flow::Stop { return End::Stopped; }
                        }
                        Some(Ok(_)) => {}
                        Some(Err(_)) => {
                            read_stop = false;
                            if self.deliver(Update::BrowserStatus(None)).await == Flow::Stop { return End::Stopped; }
                        }
                        None => return End::Stopped,
                    }
                }
                _ = card_tick.tick(), if read_cards && self.controls.follow_engine => {
                    let card = match self.call(client.desktop_card()).await {
                        Some(Ok(card)) => card,
                        Some(Err(ClientError::Rpc(error))) => {
                            if error.code == navak_ipc::roles::forbidden("desktop.card.next").code
                                || matches!(error.code, navak_ipc::ErrorCode::UnknownMethod | navak_ipc::ErrorCode::UnsupportedVersion) {
                                read_cards = false;
                            }
                            None
                        }
                        Some(Err(_)) => None,
                        None => return End::Stopped,
                    };
                    if card != shown_card {
                        shown_card = card.clone();
                        if self.deliver(Update::Panel { request: super::RequestId(u64::MAX-1),
                            outcome: Ok(PanelReply::DesktopCard(card)) }).await == Flow::Stop {
                            return End::Stopped;
                        }
                    }
                }
                // Events held while calls ran come first: they are older.
                event = self.drain.next() => match event {
                    Some(event) => match self.forward(&client, event).await {
                        Ok(()) => {}
                        Err(Halt::Stop) => return End::Stopped,
                        Err(Halt::Failed(error)) => {
                            if let Some(error) = refusal(error) {
                                return lost(Some(&error));
                            }
                        }
                    },
                    None => return lost(None),
                },
            }
        }
    }

    /// Asks for the engine-wide events and tells the window whether they
    /// come. An engine older than 1.28 is not asked at all; a refusal keeps
    /// the connection, and the panels keep reading for themselves.
    async fn follow_engine(&mut self, client: &Client) -> Result<(), Halt> {
        let on = if client.has_engine_events() {
            match self.call(client.subscribe_engine()).await {
                None => return Err(Halt::Stop),
                Some(Ok(())) => true,
                Some(Err(ClientError::Rpc(refused))) => {
                    tracing::warn!(%refused, "the engine refused the engine-wide events");
                    false
                }
                Some(Err(ClientError::UnsupportedVersion { .. })) => false,
                Some(Err(error)) => return Err(Halt::Failed(error)),
            }
        } else {
            false
        };
        self.deliver_or_halt(Update::EngineEvents(on)).await
    }

    /// Hands an engine event to the window. A summary event first goes past
    /// the list's revision: it may be stale, or call for a full read.
    async fn forward(&mut self, client: &Client, event: Event) -> Result<(), Halt> {
        match self.summaries.on_event(&event) {
            EventAction::Ignore => return Ok(()),
            EventAction::Reload => return self.read_summaries(client).await,
            EventAction::Forward => {}
        }
        if let Event::SummaryChanged { summary, .. } = &event
            && !self.known_projects.contains(&summary.project_id)
        {
            self.read_projects(client).await?;
        }
        self.deliver_or_halt(Update::Event(event)).await
    }

    /// Runs the waiting actions in order and reports each outcome. An engine
    /// that answered with an error keeps the connection; any other failure
    /// ends it, after the action has been reported as failed.
    async fn run_actions(&mut self, client: &Client) -> Result<(), Halt> {
        while let Some(request) = self.controls.next_action() {
            let Some(performed) = self.call(actions::perform(client, &request)).await else {
                return Err(Halt::Stop);
            };
            let actions::Performed { result, repeatable } = performed;
            let outcome = match &result {
                Ok(actions::Done::Sent {
                    already_accepted: true,
                }) => {
                    tracing::info!(
                        session = %request.session.0,
                        "the engine already had this message: a repeat queued nothing"
                    );
                    Ok(())
                }
                Ok(_) => Ok(()),
                Err(error) => {
                    tracing::warn!(
                        method = request.action.method(),
                        session = %request.session.0,
                        %error,
                        "the engine did not do an action"
                    );
                    Err(ActionError::of_performed(
                        &request.action,
                        error,
                        repeatable,
                    ))
                }
            };
            let done = Update::ActionDone {
                request: request.request,
                outcome,
            };
            let (update, failed) = match result {
                Ok(actions::Done::Commands(list)) => (
                    Update::Commands {
                        request: request.request,
                        session: request.session.clone(),
                        list,
                    },
                    None,
                ),
                Ok(actions::Done::Attachment(attachment)) => (
                    Update::Attachment {
                        request: request.request,
                        session: request.session.clone(),
                        attachment,
                    },
                    None,
                ),
                Ok(actions::Done::RequestInput(input)) => (
                    Update::RequestInput {
                        request: request.request,
                        session: request.session.clone(),
                        input,
                    },
                    None,
                ),
                Ok(_) => (done, None),
                Err(error) => (done, Some(error)),
            };
            self.deliver_or_halt(update).await?;
            // A request that could not even be encoded never touched the
            // connection: the other views keep it.
            if let Some(error) = failed
                && !ActionError::keeps_link(&request.action, &error)
                && let Some(error) = refusal(error)
            {
                return Err(Halt::Failed(error));
            }
        }
        Ok(())
    }

    /// Runs the waiting feed jobs in order. A job whose ticket the window
    /// retires meanwhile is abandoned mid-call; one that fails with the
    /// connection is kept for the next connection. A close is handled as
    /// soon as it is seen, between jobs as well.
    async fn run_feed(&mut self, client: &Client) -> Result<(), Halt> {
        loop {
            if std::mem::take(&mut self.controls.feed.unsubscribe) {
                let mut subscribed = std::mem::take(&mut self.controls.feed.subscribed);
                let wanted = self.controls.feed.wanted();
                let result = self
                    .call(feed::end_subscriptions(
                        client,
                        &mut Drain::default(),
                        &mut subscribed,
                        &wanted,
                    ))
                    .await;
                self.controls.feed.subscribed = subscribed;
                result.ok_or(Halt::Stop)?.map_err(Halt::Failed)?;
            }
            let Some((ticket, job)) = self.controls.feed.pop() else {
                return Ok(());
            };
            // Events read before the job go to the window before what the
            // job brings.
            self.forward_held(client).await?;
            let mut subscribed = std::mem::take(&mut self.controls.feed.subscribed);
            let wanted = self.controls.feed.wanted();
            let outcome = {
                let work = feed::run(client, &mut self.drain, &mut subscribed, &wanted, &job);
                tokio::pin!(work);
                loop {
                    tokio::select! {
                        biased;
                        command = self.controls.recv() => {
                            if self.controls.apply(command) == Flow::Stop {
                                return Err(Halt::Stop);
                            }
                            if !self.controls.feed.is_current(ticket) {
                                break None;
                            }
                        }
                        output = &mut work => break Some(output),
                    }
                }
            };
            // Exact whether the job finished or not: a subscription is
            // recorded before it is asked for and dropped once it ended.
            self.controls.feed.subscribed = subscribed;
            match outcome {
                // Abandoned; what it held is forwarded like any event.
                None => {}
                Some(Ok(outcome)) => {
                    if let Some(update) = outcome.lead {
                        self.deliver_or_halt(Update::Feed { ticket, update })
                            .await?;
                    }
                    self.forward_held(client).await?;
                    if let Some(update) = outcome.update {
                        self.deliver_or_halt(Update::Feed { ticket, update })
                            .await?;
                    }
                }
                Some(Err(error)) => {
                    self.controls.feed.retry(ticket, job);
                    return Err(Halt::Failed(error));
                }
            }
        }
    }

    /// Forwards the events calls held, oldest first. A refusal while
    /// following the list does not end the connection.
    async fn forward_held(&mut self, client: &Client) -> Result<(), Halt> {
        while let Some(event) = self.drain.take_held() {
            match self.forward(client, event).await {
                Ok(()) => {}
                Err(Halt::Failed(error)) => {
                    if let Some(error) = refusal(error) {
                        return Err(Halt::Failed(error));
                    }
                }
                Err(halt) => return Err(halt),
            }
        }
        Ok(())
    }

    /// Runs the waiting queue operations in order and reports each outcome,
    /// the way [`Self::run_actions`] does.
    async fn run_queue(&mut self, client: &Client) -> Result<(), Halt> {
        while let Some(request) = self.controls.queue.pop_front() {
            let Some(result) = self.call(queue_ops::perform(client, &request)).await else {
                return Err(Halt::Stop);
            };
            let outcome = result.as_ref().map_err(|error| {
                tracing::warn!(
                    method = request.op.method(),
                    session = %request.session.0,
                    %error,
                    "the engine did not do a queue operation"
                );
                queue_ops::classify(error)
            });
            self.deliver_or_halt(Update::Queue {
                request: request.request,
                outcome: outcome.cloned(),
            })
            .await?;
            if let Err(error) = result
                && !ActionError::is_local(&error)
                && let Some(error) = refusal(error)
            {
                return Err(Halt::Failed(error));
            }
        }
        Ok(())
    }

    /// Runs the waiting operations of the switches in order and reports
    /// each outcome, the way [`Self::run_queue`] does.
    async fn run_switches(&mut self, client: &Client) -> Result<(), Halt> {
        while let Some(request) = self.controls.next_switch() {
            let Some(result) = self.call(switch_ops::perform(client, &request)).await else {
                return Err(Halt::Stop);
            };
            let outcome = result.as_ref().map_err(|error| {
                tracing::warn!(
                    method = request.op.method(),
                    session = %request.session.0,
                    %error,
                    "the engine did not do a switch operation"
                );
                switch_ops::classify(error)
            });
            // Events read while the call waited came before its answer: a
            // session update among them is older than the row just read,
            // and reaching the window after it would roll that row back.
            // A failure on the way (a list read a reset calls for) still
            // lets the answer through: the engine has done the change.
            let held = self.forward_held(client).await;
            if let Err(Halt::Stop) = held {
                return Err(Halt::Stop);
            }
            self.deliver_or_halt(Update::Switches {
                request: request.request,
                outcome: outcome.cloned(),
            })
            .await?;
            held?;
            // An engine older than 1.7 is told apart before anything goes
            // out: the connection itself is fine.
            if let Err(error) = result
                && !ActionError::is_local(&error)
                && !matches!(error, ClientError::UnsupportedVersion { .. })
                && let Some(error) = refusal(error)
            {
                return Err(Halt::Failed(error));
            }
        }
        Ok(())
    }

    /// Reads the open requests when asked to. Answers waiting before it ran
    /// first, so the list already reflects them. An engine older than 1.8
    /// has none to read; a refusal keeps the connection.
    async fn read_requests(&mut self, client: &Client) -> Result<(), Halt> {
        if !std::mem::take(&mut self.controls.read_requests) {
            return Ok(());
        }
        // Events read before the list are older than it: they go first.
        self.forward_held(client).await?;
        match self.call(client.requests(None)).await {
            None => Err(Halt::Stop),
            Some(Ok(list)) => self.deliver_or_halt(Update::Requests(list)).await,
            Some(Err(ClientError::UnsupportedVersion { .. })) => Ok(()),
            Some(Err(ClientError::Rpc(refused))) => {
                tracing::warn!(%refused, "the engine refused to list requests");
                Ok(())
            }
            Some(Err(error)) => Err(Halt::Failed(error)),
        }
    }

    /// Refuses the answers to requests that wait from before this
    /// connection: each was given on a card the engine has not confirmed
    /// since, and the window reads the list again before it answers. Other
    /// actions keep their place.
    async fn refuse_earlier_answers(&mut self) -> Flow {
        type Waiting = VecDeque<(u64, ActionRequest)>;
        let (earlier, kept): (Waiting, Waiting) = std::mem::take(&mut self.controls.actions)
            .into_iter()
            .partition(|(_, request)| matches!(request.action, actions::SessionAction::Answer(_)));
        self.controls.actions = kept;
        for (_, request) in earlier {
            tracing::warn!(
                session = %request.session.0,
                "an answer from before the connection does not go out on it"
            );
            let update = Update::ActionDone {
                request: request.request,
                outcome: Err(ActionError::Unavailable),
            };
            if self.deliver(update).await == Flow::Stop {
                return Flow::Stop;
            }
        }
        Flow::Continue
    }

    /// Starts waiting calls of the side panels, as many as may run at once.
    fn start_panel_calls(&mut self, client: &Arc<Client>) {
        while self.panel_tasks.len() < PANEL_CALLS_IN_FLIGHT {
            let Some(PanelRequest { request, op }) = self.controls.panel.pop_front() else {
                return;
            };
            let client = Arc::clone(client);
            self.panel_in_flight.insert(request);
            self.panel_tasks.spawn(async move {
                let method = op.method();
                let outcome = panel_ops::perform(client, op)
                    .await
                    .map_err(|error| panel_ops::log_failure(method, &error));
                (request, outcome)
            });
        }
    }

    /// Hands the answer of a finished panel call to the window.
    async fn panel_call_done(
        &mut self,
        joined: Result<(RequestId, Result<PanelReply, ActionError>), tokio::task::JoinError>,
    ) -> Flow {
        match joined {
            Ok((request, outcome)) => {
                self.panel_in_flight.remove(&request);
                self.deliver(Update::Panel { request, outcome }).await
            }
            Err(error) => {
                tracing::error!(%error, "a panel call ended without an answer");
                Flow::Continue
            }
        }
    }

    /// The connection is gone: calls of the panels under way are dropped
    /// and answered [`ActionError::Unknown`] (a restart or a kill may have
    /// happened all the same), those still waiting [`ActionError::Unavailable`].
    async fn end_panel_calls(&mut self) -> Flow {
        // Dropping the set aborts its tasks and their hold on the client.
        drop(std::mem::take(&mut self.panel_tasks));
        let mut cut: Vec<RequestId> = self.panel_in_flight.drain().collect();
        cut.sort_unstable();
        for request in cut {
            let update = Update::Panel {
                request,
                outcome: Err(ActionError::Unknown),
            };
            if self.deliver(update).await == Flow::Stop {
                return Flow::Stop;
            }
        }
        while let Some(PanelRequest { request, op }) = self.controls.panel.pop_front() {
            tracing::warn!(
                method = op.method(),
                "no engine connection for a panel call"
            );
            let update = Update::Panel {
                request,
                outcome: Err(ActionError::Unavailable),
            };
            if self.deliver(update).await == Flow::Stop {
                return Flow::Stop;
            }
        }
        Flow::Continue
    }

    /// Refuses every waiting action: there is no connection to run it on.
    async fn refuse_actions(&mut self) -> Flow {
        while let Some((_, request)) = self.controls.switches.pop_front() {
            tracing::warn!(
                method = request.op.method(),
                session = %request.session.0,
                "no engine connection for a switch operation"
            );
            let update = Update::Switches {
                request: request.request,
                outcome: Err(ActionError::Unavailable),
            };
            if self.deliver(update).await == Flow::Stop {
                return Flow::Stop;
            }
        }
        while let Some(request) = self.controls.queue.pop_front() {
            tracing::warn!(
                method = request.op.method(),
                session = %request.session.0,
                "no engine connection for a queue operation"
            );
            let update = Update::Queue {
                request: request.request,
                outcome: Err(ActionError::Unavailable),
            };
            if self.deliver(update).await == Flow::Stop {
                return Flow::Stop;
            }
        }
        while let Some((_, request)) = self.controls.actions.pop_front() {
            tracing::warn!(
                method = request.action.method(),
                session = %request.session.0,
                "no engine connection for an action"
            );
            let update = Update::ActionDone {
                request: request.request,
                outcome: Err(ActionError::Unavailable),
            };
            if self.deliver(update).await == Flow::Stop {
                return Flow::Stop;
            }
        }
        Flow::Continue
    }

    /// Subscribes to the list's events and brings the window's list up to
    /// date: a full read unless it already has the engine's revision.
    async fn start_following(&mut self, client: &Client) -> Result<(), Halt> {
        self.ask(client.subscribe_summaries()).await?;
        self.read_projects(client).await?;
        if self.summaries.revision().is_some() {
            let check = ListSummaries {
                limit: 0,
                ..ListSummaries::default()
            };
            let page = self.ask(client.session_summaries(check)).await?;
            if !self.summaries.needs_read(page.revision) {
                return Ok(());
            }
        }
        self.read_summaries(client).await
    }

    /// Reads the whole list, page by page, into the window.
    async fn read_summaries(&mut self, client: &Client) -> Result<(), Halt> {
        self.summaries.read_started();
        self.deliver_or_halt(Update::SummariesReload).await?;
        let mut cursor = None;
        let mut base = None;
        loop {
            // By creation: the key never changes, so a walk visits every
            // session that existed when it began exactly once. The archive
            // comes too: the window switches views without a read, and an
            // archived row is at hand for an undo.
            let query = ListSummaries {
                view: SummaryView::All,
                order: SummaryOrder::Created,
                cursor: cursor.take(),
                limit: PAGE_LIMIT,
                ..ListSummaries::default()
            };
            let page = self.ask(client.session_summaries(query)).await?;
            base.get_or_insert(page.revision);
            if page
                .summaries
                .iter()
                .any(|summary| !self.known_projects.contains(&summary.project_id))
            {
                self.read_projects(client).await?;
            }
            cursor.clone_from(&page.next_cursor);
            self.deliver_or_halt(Update::SummaryPage(page)).await?;
            if cursor.is_none() {
                break;
            }
        }
        self.summaries.read_finished(base.unwrap_or_default());
        Ok(())
    }

    /// Reads the project names into the window.
    async fn read_projects(&mut self, client: &Client) -> Result<(), Halt> {
        let projects = self.ask(client.projects()).await?;
        self.known_projects = projects.iter().map(|project| project.id).collect();
        self.deliver_or_halt(Update::Projects(projects)).await
    }

    /// Runs one call on the connection while still obeying commands and
    /// reading engine events ([`Drain`]). `None` when the bridge must stop.
    async fn call<F: Future>(&mut self, work: F) -> Option<F::Output> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                command = self.controls.recv() => {
                    if self.controls.apply(command) == Flow::Stop {
                        return None;
                    }
                }
                output = self.drain.during(&mut work) => return Some(output),
            }
        }
    }

    /// Runs one call while still obeying commands.
    async fn ask<T>(
        &mut self,
        call: impl Future<Output = Result<T, ClientError>>,
    ) -> Result<T, Halt> {
        match self.call(call).await {
            None => Err(Halt::Stop),
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(Halt::Failed(error)),
        }
    }

    async fn deliver_or_halt(&mut self, update: Update) -> Result<(), Halt> {
        match self.deliver(update).await {
            Flow::Continue => Ok(()),
            Flow::Stop => Err(Halt::Stop),
        }
    }

    /// Starts the engine and records the outcome in `outage`. Creating a
    /// process is quick, so it runs inline on the bridge thread.
    fn launch(&mut self, outage: &mut Outage) {
        let Some(launcher) = self.launcher.as_mut() else {
            return;
        };
        match launcher() {
            Ok(pid) => {
                tracing::info!(pid, "started the engine");
                outage.record_launch(Instant::now(), true);
            }
            Err(error) => {
                tracing::error!(%error, "cannot start the engine");
                outage.record_launch(Instant::now(), false);
            }
        }
    }

    /// Waits `pause` before the next attempt, updating the screen when the
    /// outage crosses a display threshold meanwhile. An action that arrives
    /// in the pause is refused at once rather than after it.
    async fn pause(&mut self, pause: Duration, outage: &mut Outage) -> Flow {
        let end = Instant::now() + pause;
        loop {
            let now = Instant::now();
            if now >= end {
                return Flow::Continue;
            }
            let wake = outage
                .next_change(now, &self.display)
                .map_or(end, |change| change.min(end));
            tokio::select! {
                biased;
                command = self.controls.recv() => {
                    if self.controls.apply(command) == Flow::Stop {
                        return Flow::Stop;
                    }
                }
                () = tokio::time::sleep_until(wake) => {}
            }
            // A panel call asked for now must not wait for the next
            // connection: the owner may have left the panel, or the target
            // changed, by the time it would run.
            if self.end_panel_calls().await == Flow::Stop {
                return Flow::Stop;
            }
            if self.refuse_actions().await == Flow::Stop {
                return Flow::Stop;
            }
            if self.refresh(outage).await == Flow::Stop {
                return Flow::Stop;
            }
        }
    }

    /// Shows what the outage currently calls for, if anything.
    async fn refresh(&mut self, outage: &mut Outage) -> Flow {
        match outage.visible(Instant::now(), &self.display) {
            Some(state) => self.show(state).await,
            None => Flow::Continue,
        }
    }

    /// Hands a state change to the window unless it is already showing it.
    async fn show(&mut self, state: LinkState) -> Flow {
        if self.shown.as_ref() == Some(&state) {
            return Flow::Continue;
        }
        self.shown = Some(state.clone());
        self.deliver(Update::State(state)).await
    }

    /// Hands an update to the window, waiting for room (back-pressure) but
    /// never past a stop. `reserve` is cancel-safe, so nothing is half-sent.
    async fn deliver(&mut self, update: Update) -> Flow {
        match self.controls.interruptible(self.updates.reserve()).await {
            Some(Ok(permit)) => {
                permit.send(update);
                Flow::Continue
            }
            // The window dropped its receiver: nobody is listening any more.
            Some(Err(_)) | None => Flow::Stop,
        }
    }
}

/// Splits a failed call: an engine that answered with an error (an older
/// engine without the method, a bad request) keeps the connection, and the
/// list simply is not followed on it; anything else ends the connection.
fn refusal(error: ClientError) -> Option<ClientError> {
    match error {
        ClientError::Rpc(refused) => {
            tracing::warn!(%refused, "the engine refused a session list call");
            None
        }
        other => Some(other),
    }
}

fn classify(stage: &'static str, error: &ClientError) -> UnavailableReason {
    tracing::warn!(stage, %error, "the engine is unavailable");
    UnavailableReason::from_error(error)
}
