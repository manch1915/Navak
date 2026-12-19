//! Who may send a request to a server right now: the `parallel`, `serial` and `exclusive`
//! policies, with a bounded FIFO queue in front of the server.
//!
//! - `parallel`: everyone, always; nothing queues.
//! - `serial`: one request at a time; the rest wait in arrival order.
//! - `exclusive`: the server is leased to one client id. The holder's requests run at once
//!   (concurrently, if it sends several); everyone else waits until the lease ends. It ends on
//!   [`Scheduler::release`], when the holder's last client session closes, or when the holder
//!   made no call for `lease_idle` while someone else is waiting. A lease released or closed
//!   while a request of the holder still runs ends when that request finishes: the next
//!   client never shares the server with it, and the holder's new requests queue like anyone
//!   else's.
//!
//! The state is a plain mutex held only for bookkeeping, never across an await. A waiter is
//! woken through a oneshot channel after it has been admitted under the lock, so admission
//! order is exactly queue order. A waiter that gives up (timeout, cancellation, dropped
//! future) removes itself; if it was admitted in the same instant, it hands the slot on.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use navak_core::mcp::{Policy, QueuedCall};
use rmcp::model::{ProgressNotificationParam, ProgressToken};
use rmcp::service::{Peer, RoleServer};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// How often a waiting client with a progress token hears its queue position.
const POSITION_INTERVAL: Duration = Duration::from_secs(1);

/// Called with the lease holder and the queue whenever either changes.
pub(crate) type OnChange = Box<dyn Fn(Option<String>, Vec<QueuedCall>) + Send + Sync>;

/// Why a request did not get its turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The queue already holds `limit` requests.
    QueueFull { limit: usize },
    /// Waited `waited` without getting a turn.
    Timeout { waited: Duration, position: usize },
    /// The client cancelled or went away while waiting.
    Cancelled,
}

/// Where queue positions are reported to: the waiting client and its progress token.
pub(crate) struct PositionSink {
    pub(crate) peer: Peer<RoleServer>,
    pub(crate) token: ProgressToken,
    pub(crate) server: String,
}

struct Holder {
    client: String,
    /// Requests of the holder in flight.
    active: u32,
    last_call: Instant,
    /// Identifies this lease, so a ticket of an earlier lease cannot touch a later one.
    lease: u64,
    /// The lease was released, or the holder's last session closed, while a request was still
    /// running: it ends with that request and admits no new ones.
    ended: bool,
    /// An in-process read may retain its lease only after the authorized reply is ready.
    retained: bool,
}

struct Waiter {
    id: u64,
    client: String,
    since: i64,
    wake: oneshot::Sender<u64>,
    cancel: CancellationToken,
}

#[derive(Default)]
struct State {
    running: u32,
    holder: Option<Holder>,
    queue: VecDeque<Waiter>,
    next_id: u64,
    next_lease: u64,
    /// Open client sessions per client id, so a lease ends with the holder's last session.
    sessions: HashMap<String, u32>,
    lease_timer_armed: bool,
}

/// The per-server scheduler.
pub(crate) struct Scheduler {
    policy: Policy,
    retain_on_admission: bool,
    limit: usize,
    lease_idle: Option<Duration>,
    state: Mutex<State>,
    on_change: OnChange,
    me: Weak<Scheduler>,
}

/// Permission to run one request. Dropping it gives the turn to the next waiter.
pub(crate) struct Ticket {
    scheduler: Option<Arc<Scheduler>>,
    lease: u64,
}

impl Ticket {
    /// Makes this particular lease persistent only while it still permits publication.
    pub(crate) fn retain(&self) -> bool {
        self.retain_if(|| true)
    }

    pub(crate) fn retain_if(&self, delivered: impl FnOnce() -> bool) -> bool {
        let Some(scheduler) = &self.scheduler else {
            return false;
        };
        let mut state = scheduler.lock();
        let Some(holder) = state
            .holder
            .as_mut()
            .filter(|h| h.lease == self.lease && !h.ended)
        else {
            return false;
        };
        if !delivered() {
            return false;
        }
        holder.retained = true;
        holder.last_call = Instant::now();
        true
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Some(scheduler) = self.scheduler.take() {
            scheduler.finish(self.lease);
        }
    }
}

/// Removes a waiter that stops waiting for any reason.
struct WaitGuard<'a> {
    scheduler: &'a Arc<Scheduler>,
    id: u64,
    wake: oneshot::Receiver<u64>,
    done: bool,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let removed = {
            let mut state = self.scheduler.lock();
            let before = state.queue.len();
            state.queue.retain(|waiter| waiter.id != self.id);
            before != state.queue.len()
        };
        if removed {
            self.scheduler.changed();
        } else if let Ok(lease) = self.wake.try_recv() {
            // Admitted at the very moment it gave up: pass the turn on.
            self.scheduler.finish(lease);
        }
    }
}

impl Scheduler {
    pub(crate) fn new(
        policy: Policy,
        limit: usize,
        lease_idle: Option<Duration>,
        on_change: OnChange,
    ) -> Arc<Self> {
        Self::build(policy, limit, lease_idle, on_change, true)
    }

    pub(crate) fn exclusive_reader(limit: usize, idle: Duration, changed: OnChange) -> Arc<Self> {
        Self::build(Policy::Exclusive, limit, Some(idle), changed, false)
    }

    fn build(
        policy: Policy,
        limit: usize,
        lease_idle: Option<Duration>,
        on_change: OnChange,
        retain_on_admission: bool,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            policy,
            retain_on_admission,
            limit,
            lease_idle,
            state: Mutex::new(State::default()),
            on_change,
            me: me.clone(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the turn of `client`, until `deadline` or until `cancel` fires.
    pub(crate) async fn admit(
        self: &Arc<Self>,
        client: &str,
        deadline: Option<Instant>,
        cancel: &CancellationToken,
        mut position_sink: Option<PositionSink>,
    ) -> Result<Ticket, Refusal> {
        if self.policy == Policy::Parallel {
            if cancel.is_cancelled() {
                return Err(Refusal::Cancelled);
            }
            return Ok(Ticket {
                scheduler: None,
                lease: 0,
            });
        }
        let started = Instant::now();
        let (id, wake) = {
            let mut state = self.lock();
            if cancel.is_cancelled() {
                return Err(Refusal::Cancelled);
            }
            if self.expire_idle_lease(&mut state) {
                self.pump(&mut state);
            }
            let jump = state.queue.is_empty() || self.is_holder(&state, client);
            if jump && self.can_run(&state, client) {
                let lease = self.start_locked(&mut state, client);
                drop(state);
                self.changed();
                return Ok(self.ticket(lease));
            }
            if state.queue.len() >= self.limit {
                return Err(Refusal::QueueFull { limit: self.limit });
            }
            let (tx, rx) = oneshot::channel();
            state.next_id += 1;
            let id = state.next_id;
            state.queue.push_back(Waiter {
                id,
                client: client.to_owned(),
                since: crate::now_ms(),
                wake: tx,
                cancel: cancel.clone(),
            });
            (id, rx)
        };
        self.changed();
        self.arm_lease_timer();
        let mut guard = WaitGuard {
            scheduler: self,
            id,
            wake,
            done: false,
        };
        let mut reported = None;
        let mut sent = 0u32;
        loop {
            let position = self.position(id);
            if let Some(sink) = &mut position_sink
                && position.is_some()
                && position != reported
            {
                reported = position;
                sent += 1;
                report_position(sink, sent, position, self.queue_len()).await;
            }
            let timeout = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                woken = &mut guard.wake => {
                    guard.done = true;
                    return match woken {
                        Ok(lease) => Ok(self.ticket(lease)),
                        // The scheduler dropped the waiter: treat as cancelled.
                        Err(_) => Err(Refusal::Cancelled),
                    };
                }
                () = cancel.cancelled() => return Err(Refusal::Cancelled),
                () = timeout => {
                    return Err(Refusal::Timeout {
                        waited: started.elapsed(),
                        position: position.unwrap_or(0),
                    });
                }
                () = tokio::time::sleep(POSITION_INTERVAL), if position_sink.is_some() => {}
            }
        }
    }

    fn ticket(self: &Arc<Self>, lease: u64) -> Ticket {
        Ticket {
            scheduler: Some(self.clone()),
            lease,
        }
    }

    /// Whether `client` holds a lease that still admits its requests.
    fn is_holder(&self, state: &State, client: &str) -> bool {
        state
            .holder
            .as_ref()
            .is_some_and(|holder| holder.client == client && !holder.ended)
    }

    fn can_run(&self, state: &State, client: &str) -> bool {
        match self.policy {
            Policy::Parallel => true,
            Policy::Serial => state.running == 0,
            Policy::Exclusive => state.holder.is_none() || self.is_holder(state, client),
        }
    }

    /// Records a request of `client` as running and returns its lease number.
    fn start_locked(&self, state: &mut State, client: &str) -> u64 {
        state.running += 1;
        if self.policy != Policy::Exclusive {
            return 0;
        }
        if state.holder.is_none() {
            state.next_lease += 1;
            state.holder = Some(Holder {
                client: client.to_owned(),
                active: 0,
                last_call: Instant::now(),
                lease: state.next_lease,
                ended: false,
                retained: self.retain_on_admission,
            });
        }
        match state.holder.as_mut() {
            Some(holder) => {
                holder.active += 1;
                if self.retain_on_admission {
                    holder.last_call = Instant::now();
                }
                holder.lease
            }
            None => 0,
        }
    }

    /// A request finished.
    fn finish(&self, lease: u64) {
        {
            let mut state = self.lock();
            state.running = state.running.saturating_sub(1);
            if let Some(holder) = state.holder.as_mut()
                && holder.lease == lease
            {
                holder.active = holder.active.saturating_sub(1);
                // Upstream calls count when they finish. A local read renews only on
                // successful publication, so a failed or abandoned attempt cannot keep it.
                if self.retain_on_admission {
                    holder.last_call = Instant::now();
                }
                if holder.active == 0 && (holder.ended || !holder.retained) {
                    state.holder = None;
                }
            }
            self.pump(&mut state);
        }
        self.changed();
        self.arm_lease_timer();
    }

    /// Admits every waiter that may run now, in queue order.
    fn pump(&self, state: &mut State) {
        // A revoked waiter may not take ownership even if it has yet to be woken.
        state.queue.retain(|waiter| !waiter.cancel.is_cancelled());
        self.expire_idle_lease(state);
        let mut index = 0;
        while index < state.queue.len() {
            let client = state.queue[index].client.clone();
            if self.can_run(state, &client) {
                let lease = self.start_locked(state, &client);
                if let Some(waiter) = state.queue.remove(index) {
                    // A waiter that is already gone is handled by its guard.
                    let _ = waiter.wake.send(lease);
                }
                if self.policy == Policy::Serial {
                    break;
                }
            } else if self.policy == Policy::Serial {
                break;
            } else {
                index += 1;
            }
        }
    }

    /// Ends an idle lease if someone else is waiting. Returns whether the server is free now.
    fn expire_idle_lease(&self, state: &mut State) -> bool {
        let (Some(idle), Some(holder)) = (self.lease_idle, state.holder.as_mut()) else {
            return false;
        };
        if holder.ended
            || holder.last_call.elapsed() < idle
            || !state
                .queue
                .iter()
                .any(|waiter| waiter.client != holder.client)
        {
            return false;
        }
        if holder.active > 0 {
            // Existing calls finish with the lease, but new calls must wait their turn.
            holder.ended = true;
            return false;
        }
        state.holder = None;
        true
    }

    /// Makes sure an idle lease with others waiting is re-checked when it may expire.
    fn arm_lease_timer(&self) {
        let Some(idle) = self.lease_idle else { return };
        let wait = {
            let mut state = self.lock();
            let Some(holder) = state.holder.as_ref() else {
                return;
            };
            let others = state
                .queue
                .iter()
                .any(|waiter| waiter.client != holder.client);
            if holder.ended || !others || state.lease_timer_armed {
                return;
            }
            let wait = idle.saturating_sub(holder.last_call.elapsed());
            state.lease_timer_armed = true;
            wait
        };
        let me = self.me.clone();
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            if let Some(scheduler) = me.upgrade() {
                {
                    let mut state = scheduler.lock();
                    state.lease_timer_armed = false;
                    scheduler.pump(&mut state);
                }
                scheduler.changed();
                scheduler.arm_lease_timer();
            }
        });
    }

    /// Ends the lease of `client`, at once or, while one of its requests still runs, when
    /// that finishes. Returns whether it held the server.
    pub(crate) fn release(&self, client: &str) -> bool {
        {
            let mut state = self.lock();
            if !self.is_holder(&state, client) {
                return false;
            }
            let running = match state.holder.as_mut() {
                Some(holder) if holder.active > 0 => {
                    holder.ended = true;
                    true
                }
                _ => false,
            };
            if !running {
                state.holder = None;
                self.pump(&mut state);
            }
        }
        self.changed();
        true
    }

    /// A client session of `client` opened.
    pub(crate) fn session_opened(&self, client: &str) {
        *self.lock().sessions.entry(client.to_owned()).or_default() += 1;
    }

    /// A client session of `client` closed; the last one ends its lease.
    pub(crate) fn session_closed(&self, client: &str) {
        let changed = {
            let mut state = self.lock();
            let Some(count) = state.sessions.get_mut(client) else {
                return;
            };
            *count = count.saturating_sub(1);
            if *count > 0 {
                return;
            }
            state.sessions.remove(client);
            let Some(holder) = state
                .holder
                .as_mut()
                .filter(|holder| holder.client == client)
            else {
                return;
            };
            if holder.active > 0 {
                holder.ended = true;
                false
            } else {
                state.holder = None;
                self.pump(&mut state);
                true
            }
        };
        if changed {
            self.changed();
        }
    }

    /// Open session counts, to carry over to the scheduler of a reloaded server.
    pub(crate) fn sessions(&self) -> HashMap<String, u32> {
        self.lock().sessions.clone()
    }

    /// Takes over session counts from a previous scheduler.
    pub(crate) fn adopt_sessions(&self, sessions: HashMap<String, u32>) {
        self.lock().sessions = sessions;
    }

    /// The lease holder and the queue, oldest first.
    pub(crate) fn snapshot(&self) -> (Option<String>, Vec<QueuedCall>) {
        let (holder, queue, _) = self.status();
        (holder, queue)
    }

    pub(crate) fn status(&self) -> (Option<String>, Vec<QueuedCall>, u32) {
        let state = self.lock();
        let holder = state.holder.as_ref().map(|holder| holder.client.clone());
        let queue = state
            .queue
            .iter()
            .map(|waiter| QueuedCall {
                client: waiter.client.clone(),
                since: waiter.since,
            })
            .collect();
        (holder, queue, state.running)
    }

    fn position(&self, id: u64) -> Option<usize> {
        self.lock()
            .queue
            .iter()
            .position(|waiter| waiter.id == id)
            .map(|index| index + 1)
    }

    fn queue_len(&self) -> usize {
        self.lock().queue.len()
    }

    fn changed(&self) {
        let (holder, queue) = self.snapshot();
        (self.on_change)(holder, queue);
    }
}

async fn report_position(sink: &PositionSink, sent: u32, position: Option<usize>, total: usize) {
    let Some(position) = position else { return };
    let mut progress = ProgressNotificationParam::new(sink.token.clone(), f64::from(sent));
    progress.message = Some(format!(
        "waiting for MCP server {}: position {position} of {total} in its queue",
        sink.server
    ));
    let _ = sink.peer.notify_progress(progress).await;
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn an_abandoned_local_read_does_not_renew_an_existing_idle_lease() {
        let s =
            super::Scheduler::exclusive_reader(4, Duration::from_secs(120), Box::new(|_, _| {}));
        let cancel = CancellationToken::new();
        assert!(
            s.admit("reader", None, &cancel, None)
                .await
                .unwrap()
                .retain()
        );
        let old = Instant::now() - Duration::from_secs(1);
        s.lock().holder.as_mut().unwrap().last_call = old;
        let failed = s.admit("reader", None, &cancel, None).await.unwrap();
        drop(failed);
        assert_eq!(s.lock().holder.as_ref().unwrap().last_call, old);
        assert!(
            s.admit("reader", None, &cancel, None)
                .await
                .unwrap()
                .retain()
        );
        assert!(s.lock().holder.as_ref().unwrap().last_call > old);
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn scheduler(policy: Policy, limit: usize, idle: Option<Duration>) -> Arc<Scheduler> {
        Scheduler::new(policy, limit, idle, Box::new(|_, _| {}))
    }

    fn never() -> CancellationToken {
        CancellationToken::new()
    }

    async fn queued(scheduler: &Arc<Scheduler>, n: usize) {
        while scheduler.snapshot().1.len() != n {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn parallel_should_never_queue() {
        let s = scheduler(Policy::Parallel, 0, None);
        let a = s.admit("a", None, &never(), None).await.unwrap();
        let b = s.admit("b", None, &never(), None).await.unwrap();
        drop((a, b));
        assert!(s.snapshot().1.is_empty());
    }

    #[tokio::test]
    async fn serial_should_admit_in_arrival_order() {
        let s = scheduler(Policy::Serial, 8, None);
        let first = s.admit("a", None, &never(), None).await.unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for (i, client) in ["b", "c", "a"].into_iter().enumerate() {
            let s2 = s.clone();
            let order = order.clone();
            tasks.push(tokio::spawn(async move {
                let ticket = s2.admit(client, None, &never(), None).await.unwrap();
                order.lock().unwrap().push(client);
                drop(ticket);
            }));
            queued(&s, i + 1).await;
        }
        drop(first);
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), ["b", "c", "a"]);
    }

    #[tokio::test]
    async fn queue_limit_should_refuse_when_full() {
        let s = scheduler(Policy::Serial, 1, None);
        let _running = s.admit("a", None, &never(), None).await.unwrap();
        let s2 = s.clone();
        let waiting =
            tokio::spawn(async move { s2.admit("b", None, &never(), None).await.is_ok() });
        queued(&s, 1).await;
        let refused = s.admit("c", None, &never(), None).await.err();
        assert_eq!(refused, Some(Refusal::QueueFull { limit: 1 }));
        waiting.abort();
    }

    #[tokio::test]
    async fn waiter_should_leave_queue_when_cancelled_or_timed_out() {
        let s = scheduler(Policy::Serial, 4, None);
        let running = s.admit("a", None, &never(), None).await.unwrap();
        let cancel = CancellationToken::new();
        let s2 = s.clone();
        let c2 = cancel.clone();
        let waiting = tokio::spawn(async move { s2.admit("b", None, &c2, None).await.err() });
        queued(&s, 1).await;
        cancel.cancel();
        assert_eq!(waiting.await.unwrap(), Some(Refusal::Cancelled));
        assert!(s.snapshot().1.is_empty());

        let deadline = Instant::now() + Duration::from_millis(50);
        let timed_out = s.admit("c", Some(deadline), &never(), None).await.err();
        assert!(matches!(
            timed_out,
            Some(Refusal::Timeout { position: 1, .. })
        ));
        assert!(s.snapshot().1.is_empty());
        drop(running);
        // The server is free again.
        drop(s.admit("d", None, &never(), None).await.unwrap());
    }

    #[tokio::test]
    async fn exclusive_should_hold_for_one_client_until_released() {
        let s = scheduler(Policy::Exclusive, 4, None);
        let a1 = s.admit("a", None, &never(), None).await.unwrap();
        // The holder's own requests do not wait, even concurrently.
        let a2 = s.admit("a", None, &never(), None).await.unwrap();
        drop((a1, a2));
        assert_eq!(s.snapshot().0.as_deref(), Some("a"));

        let admitted = Arc::new(AtomicUsize::new(0));
        let s2 = s.clone();
        let flag = admitted.clone();
        let other = tokio::spawn(async move {
            let ticket = s2.admit("b", None, &never(), None).await.unwrap();
            flag.store(1, Ordering::SeqCst);
            ticket
        });
        queued(&s, 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            admitted.load(Ordering::SeqCst),
            0,
            "b must wait for a's lease"
        );
        assert!(s.release("a"));
        let ticket = other.await.unwrap();
        assert_eq!(s.snapshot().0.as_deref(), Some("b"));
        drop(ticket);
    }

    #[tokio::test]
    async fn release_should_wait_for_the_holders_running_request() {
        let s = scheduler(Policy::Exclusive, 4, None);
        let running = s.admit("a", None, &never(), None).await.unwrap();
        let s2 = s.clone();
        let other = tokio::spawn(async move { s2.admit("b", None, &never(), None).await });
        queued(&s, 1).await;

        let released = s.release("a");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let admitted_early = other.is_finished();
        assert!(!admitted_early, "b got the server while a's request ran");
        // The holder's next request waits behind the queue instead of extending the lease.
        let s3 = s.clone();
        let late = tokio::spawn(async move { s3.admit("a", None, &never(), None).await });
        queued(&s, 2).await;
        drop(running);
        let ticket = other.await.unwrap().unwrap();

        assert!(released);
        assert_eq!(s.snapshot().0.as_deref(), Some("b"));
        drop(ticket);
        assert!(s.release("b"));
        drop(late.await.unwrap().unwrap());
    }

    #[tokio::test]
    async fn exclusive_lease_should_end_with_the_holders_last_session() {
        let s = scheduler(Policy::Exclusive, 4, None);
        s.session_opened("a");
        s.session_opened("a");
        drop(s.admit("a", None, &never(), None).await.unwrap());
        s.session_closed("a");
        assert_eq!(s.snapshot().0.as_deref(), Some("a"));
        s.session_closed("a");
        assert_eq!(s.snapshot().0, None);
    }

    #[tokio::test]
    async fn exclusive_lease_should_expire_when_holder_is_idle_and_others_wait() {
        let s = scheduler(Policy::Exclusive, 4, Some(Duration::from_millis(100)));
        drop(s.admit("a", None, &never(), None).await.unwrap());
        let started = Instant::now();
        let ticket = s.admit("b", None, &never(), None).await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(80));
        assert_eq!(s.snapshot().0.as_deref(), Some("b"));
        drop(ticket);
    }

    #[tokio::test]
    async fn exclusive_lease_idle_time_counts_from_the_end_of_the_holders_last_call() {
        let idle = Duration::from_secs(120);
        let s = scheduler(Policy::Exclusive, 4, Some(idle));
        let cancel = never();
        let running = s.admit("a", None, &cancel, None).await.unwrap();
        // The holder's call ran longer than the idle limit while nobody was waiting.
        s.lock().holder.as_mut().unwrap().last_call = Instant::now() - Duration::from_secs(130);
        drop(running);
        let waiting = s.admit("b", None, &cancel, None);
        // The lease timer re-checks at once when the idle time looks used up.
        assert!(
            tokio::time::timeout(Duration::from_millis(200), waiting)
                .await
                .is_err(),
            "the lease expired although the holder's call has just ended"
        );
        assert_eq!(s.snapshot().0.as_deref(), Some("a"));
    }

    #[tokio::test]
    async fn an_expired_exclusive_holder_queues_behind_the_next_client() {
        use std::future::{Future, poll_fn};
        use std::task::Poll;

        let idle = Duration::from_secs(60);
        let s = scheduler(Policy::Exclusive, 4, Some(idle));
        let cancel = never();
        let running = s.admit("a", None, &cancel, None).await.unwrap();
        let mut waiting = std::pin::pin!(s.admit("b", None, &cancel, None));
        assert!(
            poll_fn(|cx| Poll::Ready(waiting.as_mut().poll(cx)))
                .await
                .is_pending()
        );

        s.lock().holder.as_mut().unwrap().last_call = Instant::now() - idle;
        let mut late = std::pin::pin!(s.admit("a", None, &cancel, None));
        assert!(
            poll_fn(|cx| Poll::Ready(late.as_mut().poll(cx)))
                .await
                .is_pending(),
            "the holder skipped the waiting client after its lease expired"
        );
        assert_eq!(
            s.snapshot()
                .1
                .iter()
                .map(|call| call.client.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        drop(running);
        let next = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(s.snapshot().0.as_deref(), Some("b"));
        drop(next);
        assert!(s.release("b"));
        drop(
            tokio::time::timeout(Duration::from_secs(2), late)
                .await
                .unwrap()
                .unwrap(),
        );
    }
}
