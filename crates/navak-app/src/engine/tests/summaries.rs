//! The bridge keeps the window's session list in step with a fake engine:
//! pages, a change while pages are read, `summary.reset`, and reconnecting.
//! The updates are fed into the real list model, as the window does.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use navak_core::model::{AgentKind, Project, ProjectId, SessionId, SessionState, SessionSummary};
use navak_ipc::{Call, ConnectionContext, Event, EventBus, Handler, Reply, RpcError, SummaryPage};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::{FakeServer, WAIT, options, stop_in_time, unique_pipe};
use crate::engine::{Bridge, Command, Update};
use crate::sessions::SessionList;

fn summary(n: usize, title: &str) -> SessionSummary {
    SessionSummary {
        provider: None,
        id: SessionId(format!("s{n:05}")),
        agent: AgentKind::Claude,
        project_id: ProjectId(1),
        title: title.to_owned(),
        state: SessionState::Idle,
        attention: None,
        pinned: false,
        archived: false,
        created_at: 1_000_000 - n as i64,
        last_activity_at: 1_000_000 - n as i64,
        preview: None,
    }
}

struct Data {
    /// Newest first, as `order: created` returns them.
    summaries: Vec<SessionSummary>,
    revision: u64,
    /// Published while the first page is answered, without touching the
    /// pages: a change that lands in the middle of a read.
    during_first_page: Option<Event>,
}

/// Answers `projects.list` and `sessions.summaries` from `data`.
struct ListEngine {
    data: Mutex<Data>,
    bus: EventBus,
    /// Every `sessions.summaries` call, `limit: 0` ones included.
    summary_calls: AtomicUsize,
}

impl ListEngine {
    fn new(bus: &EventBus, count: usize, revision: u64) -> Arc<Self> {
        Arc::new(Self {
            data: Mutex::new(Data {
                summaries: (0..count).map(|n| summary(n, "first")).collect(),
                revision,
                during_first_page: None,
            }),
            bus: bus.clone(),
            summary_calls: AtomicUsize::new(0),
        })
    }

    fn page(&self, cursor: Option<&str>, limit: u32) -> SummaryPage {
        let mut data = self.data.lock().unwrap();
        let start = cursor.map_or(0, |cursor| cursor.parse::<usize>().unwrap());
        let end = (start + limit as usize).min(data.summaries.len());
        let page = SummaryPage {
            summaries: data.summaries[start..end].to_vec(),
            next_cursor: (limit > 0 && end < data.summaries.len()).then(|| end.to_string()),
            total: data.summaries.len() as u64,
            revision: data.revision,
        };
        if start == 0
            && limit > 0
            && let Some(event) = data.during_first_page.take()
        {
            self.bus.publish(&event);
        }
        page
    }
}

impl Handler for ListEngine {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::ProjectsList => Ok(Reply::Projects(vec![Project {
                id: ProjectId(1),
                path: r"C:\p".to_owned(),
                name: "p".to_owned(),
                hidden: None,
            }])),
            Call::SessionsSummaries(query) => {
                self.summary_calls.fetch_add(1, Ordering::SeqCst);
                Ok(Reply::SummaryPage(
                    self.page(query.cursor.as_deref(), query.limit),
                ))
            }
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

/// The window side: the list model and what arrived.
struct Window {
    list: SessionList,
    seen: Vec<&'static str>,
}

impl Window {
    fn new() -> Self {
        Self {
            list: SessionList::default(),
            seen: Vec::new(),
        }
    }

    fn apply(&mut self, update: Update) {
        match update {
            Update::BrowserStatus(_)
            | Update::DictationReady(_)
            | Update::State(_)
            | Update::Commands { .. }
            | Update::Attachment { .. } => {}
            Update::Gap => self.seen.push("gap"),
            Update::Projects(_) => self.seen.push("projects"),
            Update::SummariesReload => {
                self.seen.push("reload");
                self.list.begin_reload();
            }
            Update::SummaryPage(page) => {
                self.seen.push("page");
                if self.list.apply_page(page) {
                    self.list.update();
                }
            }
            Update::ActionDone { .. } => self.seen.push("action"),
            Update::Feed { .. } => self.seen.push("feed"),
            Update::Queue { .. } => self.seen.push("queue"),
            Update::Requests(_) | Update::RequestInput { .. } => self.seen.push("requests"),
            Update::Switches { .. } => self.seen.push("switches"),
            Update::Panel { .. } => self.seen.push("panel"),
            Update::EngineEvents(_) => self.seen.push("engine events"),
            Update::Event(event) => {
                self.seen.push("event");
                self.list.apply_event(event);
                self.list.update();
            }
        }
    }

    /// Applies updates until `done` holds.
    async fn until(
        &mut self,
        updates: &mut mpsc::Receiver<Update>,
        what: &str,
        mut done: impl FnMut(&Self) -> bool,
    ) {
        timeout(WAIT, async {
            while !done(self) {
                let update = updates.recv().await.expect("the bridge closed its updates");
                self.apply(update);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}; seen {:?}", self.seen));
    }

    fn title(&self, n: usize) -> Option<&str> {
        self.list
            .summary_by_id(&SessionId(format!("s{n:05}")))
            .map(|summary| summary.title.as_str())
    }
}

fn changed(revision: u64, n: usize, title: &str) -> Event {
    Event::SummaryChanged {
        revision,
        summary: Box::new(summary(n, title)),
    }
}

/// Publishes `event` until the window has applied it (the subscription may
/// not be in place yet when the first copy goes out).
async fn publish_until(
    bus: &EventBus,
    event: &Event,
    window: &mut Window,
    updates: &mut mpsc::Receiver<Update>,
    mut applied: impl FnMut(&Window) -> bool,
) {
    timeout(WAIT, async {
        while !applied(window) {
            bus.publish(event);
            while let Ok(Some(update)) =
                timeout(std::time::Duration::from_millis(50), updates.recv()).await
            {
                window.apply(update);
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the event never reached the list; seen {:?}", window.seen));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_is_read_in_pages_and_a_change_during_the_read_follows() {
    let pipe = unique_pipe("summaries-pages");
    let bus = EventBus::new();
    let engine = ListEngine::new(&bus, 2_500, 10);
    // Row 1 is renamed after the first page was read: its new title comes
    // only as an event, which must win over the page.
    engine.data.lock().unwrap().during_first_page = Some(changed(11, 1, "renamed"));
    let server = FakeServer::start_with(&pipe, bus, Arc::clone(&engine));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();

    let mut window = Window::new();
    window
        .until(&mut updates, "the renamed row", |w| {
            w.title(1) == Some("renamed")
        })
        .await;
    assert_eq!(window.list.len(), 2_500);
    assert!(!window.list.is_loading());
    assert_eq!(window.list.revision(), Some(11));
    assert_eq!(
        window.seen,
        ["projects", "reload", "page", "page", "page", "event"],
        "three pages of 1000, then the change"
    );
    assert_eq!(engine.summary_calls.load(Ordering::SeqCst), 3);

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_newer_reset_reads_the_list_again() {
    let pipe = unique_pipe("summaries-reset");
    let bus = EventBus::new();
    let engine = ListEngine::new(&bus, 30, 10);
    let server = FakeServer::start_with(&pipe, bus.clone(), Arc::clone(&engine));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    let mut window = Window::new();
    window
        .until(&mut updates, "the first list", |w| w.list.len() == 30)
        .await;

    // An old reset changes nothing: the next thing to arrive is the marker.
    window.seen.clear();
    bus.publish(&Event::SummaryReset { revision: 10 });
    bus.publish(&changed(12, 0, "marker"));
    window
        .until(&mut updates, "the marker", |w| w.title(0) == Some("marker"))
        .await;
    assert_eq!(window.seen, ["event"]);

    // A newer one: the engine changed many rows at once.
    {
        let mut data = engine.data.lock().unwrap();
        data.summaries.push(summary(30, "imported"));
        data.summaries[5].title = "rewritten".to_owned();
        data.revision = 300;
    }
    window.seen.clear();
    bus.publish(&Event::SummaryReset { revision: 300 });
    window
        .until(&mut updates, "the re-read list", |w| w.list.len() == 31)
        .await;
    assert_eq!(window.seen, ["reload", "page"]);
    assert_eq!(window.title(5), Some("rewritten"));
    assert_eq!(
        window.title(0),
        Some("first"),
        "the pages replace the marker"
    );
    assert_eq!(window.list.revision(), Some(300));

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_reconnect_only_a_changed_list_is_read_again() {
    let pipe = unique_pipe("summaries-reconnect");
    let bus = EventBus::new();
    let engine = ListEngine::new(&bus, 20, 10);
    let server = FakeServer::start_with(&pipe, bus, Arc::clone(&engine));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    let mut window = Window::new();
    window
        .until(&mut updates, "the first list", |w| w.list.len() == 20)
        .await;
    server.stop().await;

    // The same engine comes back with nothing changed: a `limit: 0` check
    // and no read; the list stays as it was.
    let bus = EventBus::new();
    let same = ListEngine::new(&bus, 20, 10);
    let server = FakeServer::start_with(&pipe, bus.clone(), Arc::clone(&same));
    window.seen.clear();
    publish_until(
        &bus,
        &changed(11, 3, "after"),
        &mut window,
        &mut updates,
        |w| w.title(3) == Some("after"),
    )
    .await;
    assert!(
        !window.seen.contains(&"reload"),
        "an unchanged list was read again: {:?}",
        window.seen
    );
    assert_eq!(window.seen.first(), Some(&"gap"));
    assert_eq!(
        same.summary_calls.load(Ordering::SeqCst),
        1,
        "only the check"
    );
    assert_eq!(window.list.len(), 20);
    server.stop().await;

    // Back with a newer list (a row removed while the window was away): read.
    let bus = EventBus::new();
    let newer = ListEngine::new(&bus, 20, 25);
    newer.data.lock().unwrap().summaries.remove(7);
    let server = FakeServer::start_with(&pipe, bus, Arc::clone(&newer));
    window.seen.clear();
    window
        .until(&mut updates, "the re-read list", |w| w.list.len() == 19)
        .await;
    assert!(window.seen.contains(&"reload"), "{:?}", window.seen);
    assert_eq!(window.title(7), None);
    assert_eq!(window.title(3), Some("first"));

    stop_in_time(bridge).await;
    server.stop().await;
}
