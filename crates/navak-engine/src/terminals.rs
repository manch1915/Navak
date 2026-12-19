//! `terminals.*`: shells on pseudoconsoles in a session's folder, through `navak-term`.
//!
//! The folder comes from the session (its worktree, or its `cwd`), never from the client,
//! and is checked like the root of `files.*`: a local folder reached without a link, every
//! part of it held open while the shell starts in it. The shell comes from a closed list
//! found on the machine.
//!
//! Each terminal keeps the screen it last sent (its *frame*) and a number for it. When the
//! screen changes (at most once a frame, `navak-term` collapses the rest), the rows that
//! differ from the frame go to the subscribed connections as `terminal.output`. A
//! connection that reads too slowly is not queued for: the output is offered only while
//! half its queue is free, and a missed one marks the connection behind; it then gets one
//! output with `resync` and nothing else, as soon as it has room, and takes a snapshot.
//!
//! What is held: nothing while there is no terminal. A terminal holds its `navak-term`
//! session (four threads, the screen and its scrollback) until `terminals.close`, the
//! deletion or killing of its session or the removal of its worktree, the engine's stop,
//! or until its shell has exited and nobody has been subscribed to it for the configured
//! time.
//!
//! Neither the input nor the screen of a terminal is written to the log or put into an
//! error.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use navak_core::model::SessionId;
use navak_ipc::{
    ConnectionContext, ConnectionId, ErrorCode, Event, MAX_TERMINAL_COLUMNS,
    MAX_TERMINAL_HISTORY_PAGE, MAX_TERMINAL_INPUT_BYTES, MAX_TERMINAL_ROWS, Offered, RpcError,
    TermColor, TermCursor, TermLine, TermModes, TermRow, TermRun, TerminalId, TerminalInfo,
    TerminalList, TerminalOutput, TerminalShell, TerminalSnapshot,
};
use navak_sessions::{ManagerEvent, SessionManager};
use tokio::sync::{broadcast, watch};

use crate::git::GitOps;
use crate::handler::sessions_error;

/// Largest `terminal.output` sent, estimated: a bigger change goes out as `resync`, so an
/// event is never cut to fit a frame.
const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
/// Largest scrollback page of one `terminals.snapshot`, estimated; the page is shortened.
const MAX_HISTORY_BYTES: usize = 2 * 1024 * 1024;
/// Largest page of screen rows of one `terminals.snapshot`, estimated; the rest is asked for
/// with `lines_start`. With the scrollback page it stays well under the 8 MiB frame.
const MAX_SCREEN_PAGE_BYTES: usize = 4 * 1024 * 1024;
/// What a run costs on the wire besides its text, at most: every key, the largest numbers,
/// two RGB colors and every flag (175 bytes).
const RUN_OVERHEAD_BYTES: usize = 192;
/// What a row costs on the wire besides its runs, at most.
const LINE_OVERHEAD_BYTES: usize = 64;
/// How often a connection that fell behind is offered its `resync` again.
const RESYNC_RETRY: Duration = Duration::from_millis(50);
/// Shortest and longest pause of the sweep of abandoned terminals.
const SWEEP_MIN: Duration = Duration::from_secs(1);
const SWEEP_MAX: Duration = Duration::from_secs(60);

/// The limits of `[terminal]` in `config.toml`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TerminalSettings {
    pub(crate) max_per_session: usize,
    pub(crate) max_total: usize,
    pub(crate) idle: Duration,
    pub(crate) history_lines: usize,
}

impl From<&navak_core::config::TerminalConfig> for TerminalSettings {
    fn from(config: &navak_core::config::TerminalConfig) -> Self {
        Self {
            max_per_session: config.max_per_session as usize,
            max_total: config.max_total as usize,
            idle: config.idle(),
            history_lines: config.history_lines as usize,
        }
    }
}

/// Where a terminal's events go: a connection, or a stand-in in tests.
pub(crate) trait Sink: Send + Sync + 'static {
    /// The connection.
    fn id(&self) -> ConnectionId;
    /// Sends an event it must not miss; `false` when it could not take it.
    fn send(&self, event: &Event) -> bool;
    /// Offers an event it may miss; see [`navak_ipc::EventBus::offer_to`].
    fn offer(&self, event: &Event) -> Offered;
}

impl Sink for ConnectionContext {
    fn id(&self) -> ConnectionId {
        ConnectionContext::id(self)
    }

    fn send(&self, event: &Event) -> bool {
        self.send_event(event)
    }

    fn offer(&self, event: &Event) -> Offered {
        self.offer_event(event)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A shell found on this machine.
#[derive(Debug, Clone)]
pub(crate) struct Shell {
    kind: TerminalShell,
    program: PathBuf,
    args: Vec<String>,
}

/// The shells of the closed list that exist here, in the order of preference for a
/// terminal that names none: Windows PowerShell, then `cmd`, then PowerShell 7.
fn find_shells(isolated: bool) -> Vec<Shell> {
    let windows =
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let system = windows.join("System32");
    let mut found = Vec::new();
    let powershell = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
    if powershell.is_file() {
        found.push(Shell {
            kind: TerminalShell::Powershell,
            program: powershell,
            args: powershell_args(isolated),
        });
    }
    let cmd = system.join("cmd.exe");
    if cmd.is_file() {
        found.push(Shell {
            kind: TerminalShell::Cmd,
            program: cmd,
            args: if isolated {
                vec!["/d".to_owned()]
            } else {
                Vec::new()
            },
        });
    }
    if let Some(pwsh) = find_pwsh() {
        found.push(Shell {
            kind: TerminalShell::Pwsh,
            program: pwsh,
            args: powershell_args(isolated),
        });
    }
    found
}

fn powershell_args(isolated: bool) -> Vec<String> {
    let mut args = vec!["-NoLogo".to_owned()];
    if isolated {
        args.push("-NoProfile".to_owned());
    }
    args
}

/// `pwsh.exe` where its installer puts it, otherwise the first one on `PATH` (absolute
/// entries only, so the engine's working folder never counts).
fn find_pwsh() -> Option<PathBuf> {
    let installed = std::env::var_os("ProgramFiles")
        .map(|dir| Path::new(&dir).join(r"PowerShell\7\pwsh.exe"))
        .filter(|path| path.is_file());
    installed.or_else(|| {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("pwsh.exe"))
            .find(|candidate| candidate.is_file())
    })
}

/// The shells, looked up once per engine.
fn shells() -> &'static [Shell] {
    static SHELLS: OnceLock<Vec<Shell>> = OnceLock::new();
    SHELLS.get_or_init(|| {
        let isolated = cfg!(test)
            || std::env::var_os("NAVAK_TEST_TERMINAL_NO_PROFILE").as_deref()
                == Some(std::ffi::OsStr::new("1"));
        find_shells(isolated)
    })
}

/// The shell of this machine for `wanted`, or the default one; looked up off the thread
/// that serves messages.
pub(crate) async fn choose_shell(wanted: Option<TerminalShell>) -> Result<Shell, RpcError> {
    blocking(move || pick_shell(shells(), wanted)).await
}

/// The shell for `wanted`, or the default one.
fn pick_shell(available: &[Shell], wanted: Option<TerminalShell>) -> Result<Shell, RpcError> {
    match wanted {
        None => available
            .first()
            .cloned()
            .ok_or_else(|| RpcError::not_found("no shell was found on this machine")),
        Some(TerminalShell::Other) => Err(RpcError::bad_request(
            "unknown shell: use one of the shells of terminals.list",
        )),
        Some(kind) => available
            .iter()
            .find(|shell| shell.kind == kind)
            .cloned()
            .ok_or_else(|| {
                RpcError::not_found(format!(
                    "{} is not installed on this machine",
                    shell_name(kind)
                ))
            }),
    }
}

fn shell_name(kind: TerminalShell) -> &'static str {
    match kind {
        TerminalShell::Cmd => "cmd",
        TerminalShell::Powershell => "powershell",
        TerminalShell::Pwsh => "pwsh",
        TerminalShell::Other => "other",
    }
}

/// Checks a screen size from a client.
pub(crate) fn check_size(cols: u16, rows: u16) -> Result<(), RpcError> {
    if cols == 0 || cols > MAX_TERMINAL_COLUMNS || rows == 0 || rows > MAX_TERMINAL_ROWS {
        return Err(RpcError::bad_request(format!(
            "a terminal is 1 to {MAX_TERMINAL_COLUMNS} columns wide and 1 to {MAX_TERMINAL_ROWS} rows tall"
        )));
    }
    Ok(())
}

fn no_terminal() -> RpcError {
    RpcError::not_found("no such terminal")
}

/// A subscribed connection.
struct Subscriber {
    sink: Arc<dyn Sink>,
    /// It missed an output and has not yet been told to take a snapshot.
    behind: bool,
}

/// The screen last sent and its number.
#[derive(Default)]
struct Frame {
    seq: u64,
    base: Option<navak_term::Snapshot>,
}

/// One terminal.
struct Terminal {
    id: TerminalId,
    session_id: SessionId,
    shell: TerminalShell,
    /// `None` once closed.
    session: Mutex<Option<navak_term::Session>>,
    /// Locked before `session` and before `subscribers`, never after them.
    frame: Mutex<Frame>,
    subscribers: Mutex<HashMap<ConnectionId, Subscriber>>,
    exit_code: Mutex<Option<u32>>,
    /// When it was last seen with a subscriber (or opened).
    last_watched: Mutex<Instant>,
    /// A task offers `resync` to connections that fell behind.
    retrying: AtomicBool,
    runtime: tokio::runtime::Handle,
    /// Holds [`Terminal::close`] until something arrives: a close that takes its time.
    #[cfg(test)]
    close_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl Terminal {
    fn info(&self) -> TerminalInfo {
        let (cols, rows) = lock(&self.frame)
            .base
            .as_ref()
            .map_or((0, 0), |base| (base.columns, rows_of(base)));
        TerminalInfo {
            id: self.id.clone(),
            session_id: self.session_id.clone(),
            shell: self.shell,
            cols,
            rows,
            exit_code: *lock(&self.exit_code),
        }
    }

    fn live(&self) -> Option<navak_term::Snapshot> {
        lock(&self.session)
            .as_ref()
            .map(navak_term::Session::snapshot)
    }

    /// Sends what changed since the frame; the frame lock is held by the caller.
    fn publish(self: &Arc<Self>, frame: &mut Frame) {
        let Some(now) = self.live() else {
            return;
        };
        let lines = match &frame.base {
            Some(base) if base.columns == now.columns && base.lines.len() == now.lines.len() => {
                changed_rows(base, &now)
            }
            _ => all_rows(&now),
        };
        let same_rest = frame.base.as_ref().is_some_and(|base| {
            base.cursor == now.cursor
                && base.history_len == now.history_len
                && modes_of(base) == modes_of(&now)
        });
        if lines.is_empty() && same_rest {
            return;
        }
        frame.seq += 1;
        let too_big = estimate_rows(&lines) > MAX_OUTPUT_BYTES;
        let mut output = self.output(frame.seq, &now);
        if too_big {
            output.resync = true;
        } else {
            output.lines = lines;
        }
        frame.base = Some(now);
        self.deliver(&Event::TerminalOutput(Box::new(output)), frame);
    }

    /// An output of `screen` without rows.
    fn output(&self, seq: u64, screen: &navak_term::Snapshot) -> TerminalOutput {
        TerminalOutput {
            id: self.id.clone(),
            session_id: self.session_id.clone(),
            seq,
            cols: screen.columns,
            rows: rows_of(screen),
            lines: Vec::new(),
            cursor: cursor_of(screen),
            modes: modes_of(screen),
            history_len: screen.history_len as u64,
            resync: false,
        }
    }

    /// Offers `event` to every subscriber that keeps up, and `resync` to those behind.
    fn deliver(self: &Arc<Self>, event: &Event, frame: &Frame) {
        let mut subscribers = lock(&self.subscribers);
        let mut gone = Vec::new();
        let mut behind = false;
        for (id, subscriber) in subscribers.iter_mut() {
            let offered = if subscriber.behind {
                match self.resync_event(frame) {
                    Some(resync) => subscriber.sink.offer(&resync),
                    None => Offered::NoRoom,
                }
            } else {
                subscriber.sink.offer(event)
            };
            match offered {
                Offered::Sent => subscriber.behind = false,
                Offered::NoRoom => {
                    subscriber.behind = true;
                    behind = true;
                }
                Offered::Gone => gone.push(*id),
            }
        }
        for id in gone {
            subscribers.remove(&id);
        }
        drop(subscribers);
        if behind && !self.retrying.swap(true, Ordering::AcqRel) {
            let terminal = Arc::downgrade(self);
            self.runtime.spawn(retry_resync(terminal));
        }
    }

    /// The `resync` output for the frame, if there is a frame.
    fn resync_event(&self, frame: &Frame) -> Option<Event> {
        let base = frame.base.as_ref()?;
        let mut output = self.output(frame.seq, base);
        output.resync = true;
        Some(Event::TerminalOutput(Box::new(output)))
    }

    /// Offers `resync` to the connections behind; whether none is left behind.
    fn offer_resyncs(&self) -> bool {
        let frame = lock(&self.frame);
        let Some(resync) = self.resync_event(&frame) else {
            self.retrying.store(false, Ordering::Release);
            return true;
        };
        let mut subscribers = lock(&self.subscribers);
        let mut left = false;
        subscribers.retain(|_, subscriber| {
            if !subscriber.behind {
                return true;
            }
            match subscriber.sink.offer(&resync) {
                Offered::Sent => {
                    subscriber.behind = false;
                    true
                }
                Offered::NoRoom => {
                    left = true;
                    true
                }
                Offered::Gone => false,
            }
        });
        if !left {
            // Under the frame lock, like the marking in `deliver`: no connection falls
            // behind between this check and the flag.
            self.retrying.store(false, Ordering::Release);
        }
        !left
    }

    /// Called by the session's thread.
    fn on_event(self: &Arc<Self>, event: navak_term::TermEvent) {
        match event {
            navak_term::TermEvent::Changed => {
                let mut frame = lock(&self.frame);
                self.publish(&mut frame);
            }
            navak_term::TermEvent::Exited { code } => {
                {
                    let mut frame = lock(&self.frame);
                    self.publish(&mut frame);
                }
                *lock(&self.exit_code) = Some(code);
                tracing::info!(terminal = %self.id, code, "terminal shell exited");
                let event = Event::TerminalExited {
                    id: self.id.clone(),
                    session_id: self.session_id.clone(),
                    code,
                };
                for subscriber in lock(&self.subscribers).values() {
                    subscriber.sink.send(&event);
                }
            }
        }
    }

    /// Kills the shell and waits for the session's threads. Blocks.
    fn close(&self) {
        #[cfg(test)]
        if let Some(gate) = lock(&self.close_gate).take() {
            let _ = gate.recv();
        }
        let session = lock(&self.session).take();
        if let Some(session) = session {
            session.close();
        }
        lock(&self.subscribers).clear();
    }

    fn subscribe(&self, sink: Arc<dyn Sink>) {
        lock(&self.subscribers).insert(
            sink.id(),
            Subscriber {
                sink,
                behind: false,
            },
        );
        *lock(&self.last_watched) = Instant::now();
    }

    fn unsubscribe(&self, connection: ConnectionId) {
        let mut subscribers = lock(&self.subscribers);
        if subscribers.remove(&connection).is_some() && subscribers.is_empty() {
            *lock(&self.last_watched) = Instant::now();
        }
    }

    /// Exited, unwatched for at least `idle`.
    fn abandoned(&self, idle: Duration) -> bool {
        if lock(&self.exit_code).is_none() {
            return false;
        }
        if !lock(&self.subscribers).is_empty() {
            *lock(&self.last_watched) = Instant::now();
            return false;
        }
        lock(&self.last_watched).elapsed() >= idle
    }
}

async fn retry_resync(terminal: Weak<Terminal>) {
    loop {
        tokio::time::sleep(RESYNC_RETRY).await;
        let Some(terminal) = terminal.upgrade() else {
            return;
        };
        let done = tokio::task::spawn_blocking(move || terminal.offer_resyncs())
            .await
            .unwrap_or(true);
        if done {
            return;
        }
    }
}

fn rows_of(screen: &navak_term::Snapshot) -> u16 {
    u16::try_from(screen.lines.len()).unwrap_or(u16::MAX)
}

fn cursor_of(screen: &navak_term::Snapshot) -> TermCursor {
    TermCursor {
        row: screen.cursor.row,
        col: screen.cursor.column,
        visible: screen.cursor.visible,
    }
}

fn modes_of(screen: &navak_term::Snapshot) -> TermModes {
    TermModes {
        alternate_screen: screen.alternate_screen,
        mouse_reporting: screen.mouse_reporting,
        bracketed_paste: screen.bracketed_paste,
        app_cursor_keys: screen.app_cursor_keys,
    }
}

fn all_rows(screen: &navak_term::Snapshot) -> Vec<TermRow> {
    screen
        .lines
        .iter()
        .enumerate()
        .map(|(row, line)| TermRow {
            row: u16::try_from(row).unwrap_or(u16::MAX),
            line: wire_line(line),
        })
        .collect()
}

fn changed_rows(base: &navak_term::Snapshot, now: &navak_term::Snapshot) -> Vec<TermRow> {
    now.lines
        .iter()
        .zip(&base.lines)
        .enumerate()
        .filter(|(_, (new, old))| new != old)
        .map(|(row, (line, _))| TermRow {
            row: u16::try_from(row).unwrap_or(u16::MAX),
            line: wire_line(line),
        })
        .collect()
}

/// Bytes of `text` as a JSON string, at most: quotes and backslashes take two, control
/// characters up to six (`\u001b`).
fn escaped_len(text: &str) -> usize {
    text.chars()
        .map(|c| match c {
            '"' | '\\' => 2,
            c if u32::from(c) < 0x20 => 6,
            c => c.len_utf8(),
        })
        .sum::<usize>()
        + 2
}

/// Bytes of a row on the wire, at most.
fn estimate_line(line: &TermLine) -> usize {
    line.runs
        .iter()
        .map(|run| escaped_len(&run.text) + RUN_OVERHEAD_BYTES)
        .sum::<usize>()
        + LINE_OVERHEAD_BYTES
}

/// The screen's rows from `start` on, as many as fit one reply (at least one), and the
/// first row left out (`None`: the page reaches the bottom of the screen).
fn screen_page(screen: &navak_term::Snapshot, start: u16) -> (Vec<TermLine>, Option<u16>) {
    let mut page = Vec::new();
    let mut bytes = 0;
    for (row, line) in screen.lines.iter().enumerate().skip(usize::from(start)) {
        let line = wire_line(line);
        bytes += estimate_line(&line);
        if bytes > MAX_SCREEN_PAGE_BYTES && !page.is_empty() {
            return (page, u16::try_from(row).ok());
        }
        page.push(line);
    }
    (page, None)
}

fn estimate_rows(rows: &[TermRow]) -> usize {
    rows.iter().map(|row| estimate_line(&row.line)).sum()
}

fn wire_color(color: navak_term::Color) -> Option<TermColor> {
    match color {
        navak_term::Color::Default => None,
        navak_term::Color::Indexed(index) => Some(TermColor::Indexed(index)),
        navak_term::Color::Rgb(r, g, b) => Some(TermColor::Rgb([r, g, b])),
    }
}

fn wire_line(line: &navak_term::Line) -> TermLine {
    TermLine {
        runs: line
            .runs
            .iter()
            .map(|run| TermRun {
                col: run.column,
                width: run.width,
                text: run.text.clone(),
                fg: wire_color(run.style.fg),
                bg: wire_color(run.style.bg),
                bold: run.style.bold,
                dim: run.style.dim,
                italic: run.style.italic,
                underline: run.style.underline,
                strikeout: run.style.strikeout,
                inverse: run.style.inverse,
                hidden: run.style.hidden,
            })
            .collect(),
        wrapped: line.wrapped,
    }
}

/// The terminals of every session, with their limits. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Terminals {
    inner: Arc<Mutex<State>>,
    settings: TerminalSettings,
    /// Moves on whenever a start or a close ends, for those waiting for one.
    changed: Arc<watch::Sender<u64>>,
    /// Runs on the starting thread once the folder is held, right before the shell starts.
    #[cfg(test)]
    before_spawn: Arc<Mutex<Option<SpawnHook>>>,
}

/// See `Terminals::before_spawn`.
#[cfg(test)]
type SpawnHook = Box<dyn FnMut() + Send>;

/// A terminal being started.
struct Start {
    session_id: SessionId,
    /// Set, under the state's lock, when its session's terminals or all terminals are
    /// closed: the start then ends without a terminal.
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    /// Oldest first.
    terminals: Vec<Arc<Terminal>>,
    /// Terminals being started, by ticket: counted against the limits.
    starting: HashMap<u64, Start>,
    next_ticket: u64,
    /// Terminals of each session taken out of the list and not yet closed: still counted
    /// against the limits, since their shells may still run.
    closing: HashMap<SessionId, usize>,
    /// The engine stops: no terminal starts any more.
    stopping: bool,
    /// Connections whose end is already awaited, so one task waits per connection.
    awaited: HashSet<ConnectionId>,
    /// The sweep of abandoned terminals runs.
    sweeping: bool,
}

impl State {
    fn find(&self, id: &TerminalId) -> Option<Arc<Terminal>> {
        self.terminals.iter().find(|t| &t.id == id).cloned()
    }

    /// Takes out the terminals `keep` refuses; they count as closing until
    /// [`Terminals::close_all_of`] has closed them.
    fn take(&mut self, keep: impl Fn(&Terminal) -> bool) -> Vec<Arc<Terminal>> {
        let (kept, taken): (Vec<_>, Vec<_>) = std::mem::take(&mut self.terminals)
            .into_iter()
            .partition(|t| keep(t));
        self.terminals = kept;
        for terminal in &taken {
            *self.closing.entry(terminal.session_id.clone()).or_default() += 1;
        }
        taken
    }

    fn closed(&mut self, session: &SessionId) {
        if let Some(count) = self.closing.get_mut(session) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.closing.remove(session);
            }
        }
    }

    /// Cancels the starts of the sessions `which` picks; their tickets.
    fn cancel(&mut self, which: impl Fn(&SessionId) -> bool) -> Vec<u64> {
        self.starting
            .iter()
            .filter(|(_, start)| which(&start.session_id))
            .map(|(ticket, start)| {
                start.cancelled.store(true, Ordering::Release);
                *ticket
            })
            .collect()
    }

    /// Terminals counted against the limits: listed, starting and closing; of one session,
    /// or of all.
    fn count(&self, session: Option<&SessionId>) -> usize {
        let of = |id: &SessionId| session.is_none_or(|s| s == id);
        self.terminals.iter().filter(|t| of(&t.session_id)).count()
            + self.starting.values().filter(|s| of(&s.session_id)).count()
            + self
                .closing
                .iter()
                .filter(|(id, _)| of(id))
                .map(|(_, n)| n)
                .sum::<usize>()
    }
}

/// A place in the limits held by `terminals.open` from before it looks up the session until
/// its terminal is listed or gone; dropping it gives the place back.
pub(crate) struct Reservation {
    terminals: Terminals,
    ticket: u64,
    session_id: SessionId,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.terminals.state().starting.remove(&self.ticket);
        self.terminals.changed();
    }
}

/// The start ended without a terminal: its session's terminals, or all, were closed.
fn start_cancelled() -> RpcError {
    RpcError::conflict("the session's terminals were closed while this one started")
}

impl std::fmt::Debug for Terminals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminals").finish_non_exhaustive()
    }
}

/// Runs `work` on a blocking thread.
async fn blocking<T, F>(work: F) -> Result<T, RpcError>
where
    F: FnOnce() -> Result<T, RpcError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| RpcError::internal(format!("a terminal task failed: {err}")))?
}

/// Closes `terminal` on a blocking thread and waits.
async fn close_one(terminal: Arc<Terminal>) {
    tracing::info!(terminal = %terminal.id, "terminal closed");
    if let Err(err) = tokio::task::spawn_blocking(move || terminal.close()).await {
        tracing::warn!(%err, "closing a terminal failed");
    }
}

impl Terminals {
    pub(crate) fn new(settings: TerminalSettings) -> Self {
        Self {
            inner: Arc::default(),
            settings,
            changed: Arc::new(watch::Sender::new(0)),
            #[cfg(test)]
            before_spawn: Arc::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.inner)
    }

    fn changed(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Waits until `done` holds for the state; checked again after every start or close
    /// that ends.
    async fn wait_until(&self, done: impl Fn(&State) -> bool) {
        let mut changes = self.changed.subscribe();
        while !done(&self.state()) {
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// Closes terminals taken out of the list on blocking threads, all at once, and waits;
    /// each gives its place in the limits back once it is closed.
    async fn close_all_of(&self, terminals: Vec<Arc<Terminal>>) {
        let tasks: Vec<_> = terminals
            .into_iter()
            .map(|terminal| {
                let session = terminal.session_id.clone();
                (session, tokio::spawn(close_one(terminal)))
            })
            .collect();
        for (session, task) in tasks {
            if let Err(err) = task.await {
                tracing::warn!(%err, "closing a terminal failed");
            }
            self.state().closed(&session);
            self.changed();
        }
    }

    /// Takes a place in the limits for a terminal of `session_id`.
    ///
    /// # Errors
    ///
    /// `limit_reached` past a limit; `unavailable` once the engine stops.
    pub(crate) fn reserve(&self, session_id: &SessionId) -> Result<Reservation, RpcError> {
        let mut state = self.state();
        if state.stopping {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "the engine is stopping; no terminal starts",
            ));
        }
        if state.count(Some(session_id)) >= self.settings.max_per_session {
            return Err(RpcError::new(
                ErrorCode::LimitReached,
                format!(
                    "a session may have at most {} terminals; close one first",
                    self.settings.max_per_session
                ),
            ));
        }
        if state.count(None) >= self.settings.max_total {
            return Err(RpcError::new(
                ErrorCode::LimitReached,
                format!(
                    "at most {} terminals run at once; close one first",
                    self.settings.max_total
                ),
            ));
        }
        let ticket = state.next_ticket;
        state.next_ticket = state.next_ticket.wrapping_add(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        state.starting.insert(
            ticket,
            Start {
                session_id: session_id.clone(),
                cancelled: Arc::clone(&cancelled),
            },
        );
        drop(state);
        Ok(Reservation {
            terminals: self.clone(),
            ticket,
            session_id: session_id.clone(),
            cancelled,
        })
    }

    /// [`Self::reserve`], then [`Self::open_reserved`].
    #[cfg(test)]
    pub(crate) async fn open(
        &self,
        session_id: SessionId,
        dir: PathBuf,
        shell: Option<TerminalShell>,
        size: (u16, u16),
        subscriber: Arc<dyn Sink>,
        closed: impl Future<Output = ()> + Send + 'static,
    ) -> Result<TerminalInfo, RpcError> {
        check_size(size.0, size.1)?;
        let shell = choose_shell(shell).await?;
        let reservation = self.reserve(&session_id)?;
        self.open_reserved(reservation, dir, shell, size, subscriber, closed)
            .await
    }

    /// Starts `shell` in `dir` (the folder of the reservation's session) and subscribes
    /// `subscriber`, whose connection ends when `closed` completes.
    ///
    /// The terminal is listed under the same lock under which a close of its session or of
    /// all terminals cancels it: either it is listed first and closed with the others, or it
    /// is cancelled first and closed here, before its place is given back.
    pub(crate) async fn open_reserved(
        &self,
        reservation: Reservation,
        dir: PathBuf,
        shell: Shell,
        (cols, rows): (u16, u16),
        subscriber: Arc<dyn Sink>,
        closed: impl Future<Output = ()> + Send + 'static,
    ) -> Result<TerminalInfo, RpcError> {
        check_size(cols, rows)?;
        let terminal = self
            .start(
                &reservation,
                dir,
                shell,
                (cols, rows),
                Arc::clone(&subscriber),
            )
            .await?;
        let mut state = self.state();
        if reservation.cancelled.load(Ordering::Acquire) {
            drop(state);
            close_one(terminal).await;
            drop(reservation);
            return Err(start_cancelled());
        }
        state.terminals.push(Arc::clone(&terminal));
        state.starting.remove(&reservation.ticket);
        let first_wait = state.awaited.insert(subscriber.id());
        let sweep = !std::mem::replace(&mut state.sweeping, true);
        drop(state);
        drop(reservation);
        if first_wait {
            self.forget_when(subscriber.id(), closed);
        }
        if sweep {
            tokio::spawn(self.clone().sweep());
        }
        tracing::info!(
            terminal = %terminal.id,
            session = %terminal.session_id,
            shell = shell_name(terminal.shell),
            "terminal opened"
        );
        Ok(terminal.info())
    }

    async fn start(
        &self,
        reservation: &Reservation,
        dir: PathBuf,
        shell: Shell,
        (cols, rows): (u16, u16),
        subscriber: Arc<dyn Sink>,
    ) -> Result<Arc<Terminal>, RpcError> {
        let terminal = Arc::new(Terminal {
            id: TerminalId(format!("t-{}", uuid::Uuid::new_v4().simple())),
            session_id: reservation.session_id.clone(),
            shell: shell.kind,
            session: Mutex::new(None),
            frame: Mutex::new(Frame::default()),
            subscribers: Mutex::new(HashMap::new()),
            exit_code: Mutex::new(None),
            last_watched: Mutex::new(Instant::now()),
            retrying: AtomicBool::new(false),
            runtime: tokio::runtime::Handle::current(),
            #[cfg(test)]
            close_gate: Mutex::new(None),
        });
        // Before the shell starts: the opener gets every output from the first one on.
        terminal.subscribe(subscriber);
        let history_lines = self.settings.history_lines;
        let started = Arc::clone(&terminal);
        let cancelled = Arc::clone(&reservation.cancelled);
        #[cfg(test)]
        let before_spawn = Arc::clone(&self.before_spawn);
        blocking(move || {
            let changed =
                || RpcError::not_found("the session's folder changed while the terminal started");
            let root = navak_files::Root::new(&dir).map_err(|_| {
                RpcError::not_found(
                    "the session's folder is not an existing local folder reached without links",
                )
            })?;
            // Every part of the folder stays open, so none can be swapped for a link until
            // the shell runs there (and holds it as its own working folder).
            let held = root.hold().map_err(|_| changed())?;
            // The folder the shell gets is the held one, spelled as a program takes it; a
            // name that spelling would turn into another folder's is refused.
            let cwd = held.launch_path().map_err(|_| {
                RpcError::not_found("the session's folder has a name a shell cannot be started in")
            })?;
            #[cfg(test)]
            if let Some(hook) = lock(&before_spawn).as_mut() {
                hook();
            }
            if cancelled.load(Ordering::Acquire) {
                return Err(start_cancelled());
            }
            let events = Arc::downgrade(&started);
            let session = navak_term::Session::open(
                navak_term::SessionOptions {
                    program: Some(shell.program),
                    args: shell.args,
                    cwd: Some(cwd),
                    columns: cols,
                    rows,
                    history_lines,
                    ..navak_term::SessionOptions::default()
                },
                move |event| {
                    if let Some(terminal) = events.upgrade() {
                        terminal.on_event(event);
                    }
                },
            )
            .map_err(|err| RpcError::internal(format!("cannot start the terminal: {err}")))?;
            // A held folder cannot be renamed or deleted, but an empty one can become a
            // mount point in place; the shell may then have opened what it leads to.
            if held.check_unchanged().is_err() {
                session.close();
                return Err(changed());
            }
            drop(held);
            *lock(&started.session) = Some(session);
            // Output that came before the session was stored is on the screen; send it.
            let mut frame = lock(&started.frame);
            started.publish(&mut frame);
            Ok(())
        })
        .await?;
        Ok(terminal)
    }

    fn get(&self, id: &TerminalId) -> Result<Arc<Terminal>, RpcError> {
        self.state().find(id).ok_or_else(no_terminal)
    }

    /// `terminals.input`.
    pub(crate) fn input(&self, id: &TerminalId, data: &str) -> Result<(), RpcError> {
        if data.len() > MAX_TERMINAL_INPUT_BYTES {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                format!("terminal input may be at most {MAX_TERMINAL_INPUT_BYTES} bytes per call"),
            ));
        }
        let terminal = self.get(id)?;
        let session = lock(&terminal.session);
        let session = session.as_ref().ok_or_else(no_terminal)?;
        session.write(data.as_bytes()).map_err(|err| match err {
            navak_term::Error::Full => RpcError::new(
                ErrorCode::LimitReached,
                "the terminal's shell is not reading its input; nothing more is taken until it \
                 does",
            ),
            _ => RpcError::conflict("the terminal's shell has exited"),
        })
    }

    /// `terminals.resize`.
    pub(crate) async fn resize(
        &self,
        id: &TerminalId,
        cols: u16,
        rows: u16,
    ) -> Result<(), RpcError> {
        check_size(cols, rows)?;
        let terminal = self.get(id)?;
        blocking(move || {
            let session = lock(&terminal.session);
            let session = session.as_ref().ok_or_else(no_terminal)?;
            session.resize(cols, rows).map_err(|err| match err {
                navak_term::Error::Closed => RpcError::conflict("the terminal's shell has exited"),
                other => RpcError::internal(format!("cannot resize the terminal: {other}")),
            })
        })
        .await
    }

    /// `terminals.close`.
    pub(crate) async fn close(&self, id: &TerminalId) -> Result<(), RpcError> {
        let taken = self.state().take(|t| &t.id != id);
        if taken.is_empty() {
            return Err(no_terminal());
        }
        self.close_all_of(taken).await;
        Ok(())
    }

    /// Closes every terminal of `session` (it was deleted or killed, or its worktree
    /// removed), and returns once those that were starting have ended too: none is left
    /// running afterwards.
    pub(crate) async fn close_session(&self, session: &SessionId) {
        let (taken, cancelled) = {
            let mut state = self.state();
            let cancelled = state.cancel(|id| id == session);
            (state.take(|t| &t.session_id != session), cancelled)
        };
        self.close_all_of(taken).await;
        self.wait_until(|state| cancelled.iter().all(|t| !state.starting.contains_key(t)))
            .await;
    }

    /// Closes every terminal and lets none start any more: the engine stops. Returns once
    /// every terminal, also one that was starting, is closed.
    pub(crate) async fn close_all(&self) {
        let taken = {
            let mut state = self.state();
            state.stopping = true;
            state.cancel(|_| true);
            state.take(|_| false)
        };
        self.close_all_of(taken).await;
        self.wait_until(|state| state.starting.is_empty() && state.closing.is_empty())
            .await;
    }

    /// `terminals.list`.
    pub(crate) async fn list(&self, session: Option<&SessionId>) -> Result<TerminalList, RpcError> {
        let terminals: Vec<TerminalInfo> = self
            .state()
            .terminals
            .iter()
            .filter(|t| session.is_none_or(|s| &t.session_id == s))
            .map(|t| t.info())
            .collect();
        let shells = blocking(|| Ok(shells().iter().map(|s| s.kind).collect())).await?;
        Ok(TerminalList { terminals, shells })
    }

    /// `terminals.snapshot`.
    pub(crate) async fn snapshot(
        &self,
        id: &TerminalId,
        history_start: Option<u64>,
        history_count: Option<u32>,
        lines_start: Option<u16>,
    ) -> Result<TerminalSnapshot, RpcError> {
        let terminal = self.get(id)?;
        blocking(move || {
            let mut frame = lock(&terminal.frame);
            // The frame catches up first, so the outputs after it apply on top.
            terminal.publish(&mut frame);
            let base = frame.base.as_ref().ok_or_else(no_terminal)?;
            let lines_start = lines_start.unwrap_or(0).min(rows_of(base));
            let (lines, lines_next) = screen_page(base, lines_start);
            let count = history_count.unwrap_or(0).min(MAX_TERMINAL_HISTORY_PAGE) as usize;
            let len = base.history_len;
            let start = history_start.map_or(len.saturating_sub(count), |start| {
                usize::try_from(start).unwrap_or(usize::MAX).min(len)
            });
            let mut history = Vec::new();
            if count > 0 {
                let lines = lock(&terminal.session)
                    .as_ref()
                    .map(|session| session.history(start, count))
                    .unwrap_or_default();
                let mut bytes = 0;
                for line in &lines {
                    let line = wire_line(line);
                    bytes += estimate_line(&line);
                    if bytes > MAX_HISTORY_BYTES && !history.is_empty() {
                        break;
                    }
                    history.push(line);
                }
            }
            Ok(TerminalSnapshot {
                id: terminal.id.clone(),
                seq: frame.seq,
                cols: base.columns,
                rows: rows_of(base),
                lines,
                lines_start,
                lines_next,
                cursor: cursor_of(base),
                modes: modes_of(base),
                history_len: len as u64,
                history_start: start as u64,
                history,
                exit_code: *lock(&terminal.exit_code),
            })
        })
        .await
    }

    /// `terminals.subscribe` for `subscriber`, until it unsubscribes or `closed` completes.
    pub(crate) fn subscribe(
        &self,
        id: &TerminalId,
        subscriber: Arc<dyn Sink>,
        closed: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), RpcError> {
        let terminal = self.get(id)?;
        let connection = subscriber.id();
        terminal.subscribe(subscriber);
        if self.state().awaited.insert(connection) {
            self.forget_when(connection, closed);
        }
        Ok(())
    }

    /// `terminals.unsubscribe`. Not subscribed is not an error.
    pub(crate) fn unsubscribe(
        &self,
        id: &TerminalId,
        connection: ConnectionId,
    ) -> Result<(), RpcError> {
        self.get(id)?.unsubscribe(connection);
        Ok(())
    }

    fn forget_when(
        &self,
        connection: ConnectionId,
        closed: impl Future<Output = ()> + Send + 'static,
    ) {
        let this = self.clone();
        tokio::spawn(async move {
            closed.await;
            this.forget(connection);
        });
    }

    /// The connection ended: all its subscriptions go.
    fn forget(&self, connection: ConnectionId) {
        let terminals = {
            let mut state = self.state();
            state.awaited.remove(&connection);
            state.terminals.clone()
        };
        for terminal in terminals {
            terminal.unsubscribe(connection);
        }
    }

    /// Removes abandoned terminals until there are none left at all.
    async fn sweep(self) {
        let pause = (self.settings.idle / 2).clamp(SWEEP_MIN, SWEEP_MAX);
        loop {
            tokio::time::sleep(pause).await;
            let idle = self.settings.idle;
            let (abandoned, empty) = {
                let mut state = self.state();
                let abandoned = state.take(|t| !t.abandoned(idle));
                let empty = state.terminals.is_empty() && state.starting.is_empty();
                if empty {
                    state.sweeping = false;
                }
                (abandoned, empty)
            };
            self.close_all_of(abandoned).await;
            if empty {
                return;
            }
        }
    }

    /// Terminals and connections awaited, for tests.
    #[cfg(test)]
    fn counts(&self) -> (usize, usize) {
        let state = self.state();
        (state.terminals.len(), state.awaited.len())
    }
}

/// The terminals for the engine: the session's folder comes from the session.
#[derive(Clone)]
pub(crate) struct TerminalOps {
    manager: SessionManager,
    terminals: Terminals,
    git: GitOps,
}

impl std::fmt::Debug for TerminalOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalOps").finish_non_exhaustive()
    }
}

fn closed_of(ctx: &ConnectionContext) -> impl Future<Output = ()> + Send + 'static {
    let ctx = ctx.clone();
    async move { ctx.closed().await }
}

impl TerminalOps {
    /// `terminals` is the registry `git` closes terminals in before it removes a worktree.
    pub(crate) fn new(manager: SessionManager, terminals: Terminals, git: GitOps) -> Self {
        Self {
            manager,
            terminals,
            git,
        }
    }

    /// `terminals.open`.
    pub(crate) async fn open(
        &self,
        open: navak_ipc::OpenTerminal,
        ctx: &ConnectionContext,
    ) -> Result<TerminalInfo, RpcError> {
        check_size(open.cols, open.rows)?;
        let shell = choose_shell(open.shell).await?;
        // The place is taken before the session is read: a kill, a deletion or a worktree
        // removal that happens from here on cancels this start (see `close_session`).
        let reservation = self.terminals.reserve(&open.session_id)?;
        let session = self
            .manager
            .session(&open.session_id)
            .await
            .map_err(sessions_error)?;
        let dir = self.git.live_session_dir(&session).await?;
        let info = self
            .terminals
            .open_reserved(
                reservation,
                dir,
                shell,
                (open.cols, open.rows),
                Arc::new(ctx.clone()),
                closed_of(ctx),
            )
            .await?;
        // The session may have been deleted while the shell started; its terminals were
        // closed then, before this one was counted.
        if let Err(err) = self.manager.session(&open.session_id).await {
            let err = sessions_error(err);
            if err.code == ErrorCode::NotFound {
                self.terminals.close(&info.id).await.ok();
            }
            return Err(err);
        }
        Ok(info)
    }

    /// `terminals.input`.
    pub(crate) fn input(&self, input: &navak_ipc::TerminalInput) -> Result<(), RpcError> {
        self.terminals.input(&input.id, &input.data)
    }

    /// `terminals.resize`.
    pub(crate) async fn resize(&self, resize: &navak_ipc::ResizeTerminal) -> Result<(), RpcError> {
        self.terminals
            .resize(&resize.id, resize.cols, resize.rows)
            .await
    }

    /// `terminals.close`.
    pub(crate) async fn close(&self, id: &TerminalId) -> Result<(), RpcError> {
        self.terminals.close(id).await
    }

    /// `terminals.list`.
    pub(crate) async fn list(&self, session: Option<&SessionId>) -> Result<TerminalList, RpcError> {
        if let Some(session) = session {
            self.manager
                .session(session)
                .await
                .map_err(sessions_error)?;
        }
        self.terminals.list(session).await
    }

    /// `terminals.snapshot`.
    pub(crate) async fn snapshot(
        &self,
        query: navak_ipc::TerminalSnapshotQuery,
    ) -> Result<TerminalSnapshot, RpcError> {
        self.terminals
            .snapshot(
                &query.id,
                query.history_start,
                query.history_count,
                query.lines_start,
            )
            .await
    }

    /// `terminals.subscribe`.
    pub(crate) fn subscribe(
        &self,
        id: &TerminalId,
        ctx: &ConnectionContext,
    ) -> Result<(), RpcError> {
        self.terminals
            .subscribe(id, Arc::new(ctx.clone()), closed_of(ctx))
    }

    /// `terminals.unsubscribe`.
    pub(crate) fn unsubscribe(
        &self,
        id: &TerminalId,
        ctx: &ConnectionContext,
    ) -> Result<(), RpcError> {
        self.terminals.unsubscribe(id, ctx.id())
    }

    /// The session's processes were killed, or the session deleted: its terminals go too,
    /// also one that was starting.
    pub(crate) async fn session_killed(&self, session: &SessionId) {
        self.terminals.close_session(session).await;
    }

    /// The engine stops.
    pub(crate) async fn close_all(&self) {
        self.terminals.close_all().await;
    }

    /// Closes the terminals of every session that is deleted, until `events` ends.
    pub(crate) async fn follow_sessions(self, mut events: broadcast::Receiver<ManagerEvent>) {
        loop {
            match events.recv().await {
                Ok(ManagerEvent::SessionDeleted(session)) => {
                    self.terminals.close_session(&session).await;
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => self.close_orphans().await,
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// Closes the terminals whose session no longer exists: a deletion may have been missed.
    async fn close_orphans(&self) {
        let sessions: HashSet<SessionId> = self
            .terminals
            .state()
            .terminals
            .iter()
            .map(|t| t.session_id.clone())
            .collect();
        for session in sessions {
            if let Err(err) = self.manager.session(&session).await
                && sessions_error(err).code == ErrorCode::NotFound
            {
                self.terminals.close_session(&session).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection that takes `room` outputs, then has no room until given more.
    struct Probe {
        id: ConnectionId,
        room: Mutex<usize>,
        events: Mutex<Vec<Event>>,
    }

    impl Sink for Probe {
        fn id(&self) -> ConnectionId {
            self.id
        }

        fn send(&self, event: &Event) -> bool {
            lock(&self.events).push(event.clone());
            true
        }

        fn offer(&self, event: &Event) -> Offered {
            let mut room = lock(&self.room);
            if *room == 0 {
                return Offered::NoRoom;
            }
            *room -= 1;
            drop(room);
            lock(&self.events).push(event.clone());
            Offered::Sent
        }
    }

    fn probe(id: u64, room: usize) -> Arc<Probe> {
        Arc::new(Probe {
            id: ConnectionId(id),
            room: Mutex::new(room),
            events: Mutex::new(Vec::new()),
        })
    }

    fn settings(per_session: usize, total: usize) -> TerminalSettings {
        TerminalSettings {
            max_per_session: per_session,
            max_total: total,
            idle: Duration::from_secs(1),
            history_lines: 100,
        }
    }

    fn sid(id: &str) -> SessionId {
        SessionId(id.to_owned())
    }

    fn outputs(probe: &Probe) -> Vec<TerminalOutput> {
        lock(&probe.events)
            .iter()
            .filter_map(|event| match event {
                Event::TerminalOutput(output) => Some((**output).clone()),
                _ => None,
            })
            .collect()
    }

    fn screen_text(lines: &[TermLine]) -> String {
        lines
            .iter()
            .map(|line| {
                line.runs
                    .iter()
                    .map(|r| r.text.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
        for _ in 0..400 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn test_shells_should_skip_startup_profiles() {
        let interactive = find_shells(false);
        for shell in shells() {
            let normal =
                pick_shell(&interactive, Some(shell.kind)).unwrap_or_else(|e| panic!("{e:?}"));
            assert_eq!(normal.program, shell.program);
            match shell.kind {
                TerminalShell::Cmd => {
                    assert!(normal.args.is_empty());
                    assert_eq!(shell.args, ["/d"]);
                }
                TerminalShell::Powershell | TerminalShell::Pwsh => {
                    assert_eq!(normal.args, ["-NoLogo"]);
                    assert_eq!(shell.args, ["-NoLogo", "-NoProfile"]);
                }
                TerminalShell::Other => panic!("unexpected shell"),
            }
        }
    }

    async fn open_cmd(
        terminals: &Terminals,
        session: &str,
        dir: &Path,
        sink: Arc<Probe>,
    ) -> Result<TerminalInfo, RpcError> {
        terminals
            .open(
                sid(session),
                dir.to_path_buf(),
                Some(TerminalShell::Cmd),
                (80, 10),
                sink,
                std::future::pending(),
            )
            .await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reader_that_falls_behind_should_get_one_resync_and_no_queue() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let terminals = Terminals::new(settings(4, 16));
        let slow = probe(1, 1);
        let rows: String = (1..=200).map(|n| format!("line {n}\r\n")).collect();
        std::fs::write(dir.path().join("rows.txt"), rows).unwrap_or_else(|e| panic!("{e}"));
        // The batch program announces its own readiness and waits for a line of input.
        std::fs::write(
            dir.path().join("stream.cmd"),
            b"@echo off\r\necho reader-ready\r\nset /p gate=\r\ntype rows.txt\r\nexit /b 0\r\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let mut shell = choose_shell(Some(TerminalShell::Cmd))
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
        shell
            .args
            .extend(["/q", "/c", "stream.cmd"].map(str::to_owned));
        let reservation = terminals
            .reserve(&sid("s1"))
            .unwrap_or_else(|e| panic!("{e:?}"));
        let info = terminals
            .open_reserved(
                reservation,
                dir.path().to_owned(),
                shell,
                (80, 10),
                slow.clone(),
                std::future::pending(),
            )
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
        let terminal = terminals.get(&info.id).unwrap_or_else(|e| panic!("{e:?}"));
        wait_for("the batch reader to reach its input gate", || {
            terminal
                .live()
                .is_some_and(|s| s.lines.iter().any(|l| l.text() == "reader-ready"))
        })
        .await;
        terminals
            .input(&info.id, "go\r")
            .unwrap_or_else(|e| panic!("{e:?}"));
        // Exited is published after the final screen update, even to a full subscriber.
        wait_for("the batch to publish its final frame", || {
            *lock(&terminal.exit_code) == Some(0)
        })
        .await;
        assert_eq!(outputs(&slow).len(), 1);
        *lock(&slow.room) = 100;
        wait_for("the resync retry to finish", || {
            !terminal.retrying.load(Ordering::Acquire)
        })
        .await;
        let after = outputs(&slow);
        let snapshot = terminals
            .snapshot(&info.id, None, Some(50), None)
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
        terminals
            .close(&info.id)
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));

        let [first, recovered] = after.as_slice() else {
            panic!(
                "expected one accepted output and one resync, got {} outputs",
                after.len()
            );
        };
        assert!(!first.resync);
        assert!(recovered.resync && recovered.lines.is_empty());
        assert!(recovered.seq > first.seq);
        assert_eq!(snapshot.seq, recovered.seq);
        let text = format!(
            "{}\n{}",
            screen_text(&snapshot.history),
            screen_text(&snapshot.lines)
        );
        let lines: Vec<_> = text.lines().map(str::trim_end).collect();
        let expected: Vec<_> = (181..=200).map(|n| format!("line {n}")).collect();
        assert!(
            lines
                .windows(expected.len())
                .any(|rows| rows == expected.as_slice()),
            "{text}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn limits_should_be_refused_with_their_code_and_a_closed_connection_should_unsubscribe() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let terminals = Terminals::new(settings(1, 2));
        let first = open_cmd(&terminals, "s1", dir.path(), probe(1, 1000))
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
        let same_session = open_cmd(&terminals, "s1", dir.path(), probe(1, 1000)).await;
        let _second = open_cmd(&terminals, "s2", dir.path(), probe(1, 1000))
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
        let over_total = open_cmd(&terminals, "s3", dir.path(), probe(1, 1000)).await;
        let unknown_shell = terminals
            .open(
                sid("s3"),
                dir.path().to_path_buf(),
                Some(TerminalShell::Other),
                (80, 10),
                probe(1, 1),
                std::future::pending(),
            )
            .await;
        let too_wide = terminals
            .open(
                sid("s3"),
                dir.path().to_path_buf(),
                None,
                (MAX_TERMINAL_COLUMNS + 1, 10),
                probe(1, 1),
                std::future::pending(),
            )
            .await;

        // A connection that ends loses its subscription.
        let (end, ended) = tokio::sync::oneshot::channel::<()>();
        let watcher = probe(7, 1000);
        terminals
            .subscribe(
                &first.id,
                Arc::clone(&watcher) as Arc<dyn Sink>,
                async move {
                    let _ = ended.await;
                },
            )
            .unwrap_or_else(|e| panic!("{e:?}"));
        let subscribed = terminals
            .get(&first.id)
            .map(|t| lock(&t.subscribers).contains_key(&ConnectionId(7)))
            .unwrap_or(false);
        drop(end);
        wait_for("the subscription to go", || {
            terminals
                .get(&first.id)
                .is_ok_and(|t| !lock(&t.subscribers).contains_key(&ConnectionId(7)))
        })
        .await;
        let counts = terminals.counts();
        terminals.close_all().await;

        let code =
            |result: Result<TerminalInfo, RpcError>| result.map(|_| ()).err().map(|e| e.code);
        assert_eq!(code(same_session), Some(ErrorCode::LimitReached));
        assert_eq!(code(over_total), Some(ErrorCode::LimitReached));
        assert_eq!(code(unknown_shell), Some(ErrorCode::BadRequest));
        assert_eq!(code(too_wide), Some(ErrorCode::BadRequest));
        assert!(subscribed);
        assert_eq!(
            counts,
            (2, 1),
            "connection 1 is still awaited, connection 7 is not"
        );
        assert_eq!(terminals.counts().0, 0);
    }

    /// Pauses every start once its folder is held, right before the shell: the receiver
    /// hears that a start got there, the sender lets it go on (dropping it lets all go).
    fn pause_starts(
        terminals: &Terminals,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached_tx, reached) = std::sync::mpsc::channel();
        let (go, go_rx) = std::sync::mpsc::channel::<()>();
        *lock(&terminals.before_spawn) = Some(Box::new(move || {
            let _ = reached_tx.send(());
            let _ = go_rx.recv();
        }));
        (reached, go)
    }

    fn code_of(result: &Result<TerminalInfo, RpcError>) -> Option<ErrorCode> {
        result.as_ref().err().map(|err| err.code.clone())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_terminal_starting_when_its_session_is_killed_should_not_be_left_running() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let terminals = Terminals::new(settings(4, 16));
        let (reached, go) = pause_starts(&terminals);
        let opening = tokio::spawn({
            let (terminals, dir) = (terminals.clone(), dir.path().to_path_buf());
            async move { open_cmd(&terminals, "s1", &dir, probe(1, 1000)).await }
        });
        wait_for("the start to pause", || reached.try_recv().is_ok()).await;
        let killing = tokio::spawn({
            let terminals = terminals.clone();
            async move { terminals.close_session(&sid("s1")).await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = go.send(());
        let opened = opening.await.unwrap_or_else(|e| panic!("{e}"));
        killing.await.unwrap_or_else(|e| panic!("{e}"));
        let left = terminals.counts().0;
        terminals.close_all().await;

        assert!(
            opened.is_err(),
            "a terminal started for a session killed meanwhile and stayed open"
        );
        assert_eq!(left, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_terminal_starting_when_the_engine_stops_should_not_outlive_the_stop() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let terminals = Terminals::new(settings(4, 16));
        let (reached, go) = pause_starts(&terminals);
        let opening = tokio::spawn({
            let (terminals, dir) = (terminals.clone(), dir.path().to_path_buf());
            async move { open_cmd(&terminals, "s1", &dir, probe(1, 1000)).await }
        });
        wait_for("the start to pause", || reached.try_recv().is_ok()).await;
        let stopping = tokio::spawn({
            let terminals = terminals.clone();
            async move { terminals.close_all().await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let stopped_before_the_start_ended = stopping.is_finished();
        drop(go);
        let opened = opening.await.unwrap_or_else(|e| panic!("{e}"));
        stopping.await.unwrap_or_else(|e| panic!("{e}"));
        let left = terminals.counts().0;
        let after_stop = open_cmd(&terminals, "s2", dir.path(), probe(2, 1000)).await;
        let left_after = terminals.counts().0;
        terminals.close_all().await;

        assert!(
            !stopped_before_the_start_ended,
            "the stop returned while a terminal was still starting"
        );
        assert!(opened.is_err(), "a terminal started after the stop");
        assert_eq!(left, 0);
        assert!(after_stop.is_err(), "a terminal opened after the stop");
        assert_eq!(left_after, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_closing_terminal_should_keep_its_place_in_the_limits_until_it_is_gone() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let terminals = Terminals::new(settings(1, 1));
        let first = open_cmd(&terminals, "s1", dir.path(), probe(1, 1000))
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
        let first_terminal = terminals.get(&first.id).unwrap_or_else(|e| panic!("{e:?}"));
        let (release, gate) = std::sync::mpsc::channel();
        *lock(&first_terminal.close_gate) = Some(gate);
        let closing = tokio::spawn({
            let (terminals, id) = (terminals.clone(), first.id.clone());
            async move { terminals.close(&id).await }
        });
        wait_for("the close to begin", || terminals.counts().0 == 0).await;
        let while_closing = open_cmd(&terminals, "s2", dir.path(), probe(2, 1000)).await;
        let shell_still_there = lock(&first_terminal.session).is_some();
        let _ = release.send(());
        let _ = closing.await;
        let after_close = open_cmd(&terminals, "s2", dir.path(), probe(2, 1000)).await;
        terminals.close_all().await;

        assert!(shell_still_there);
        assert_eq!(
            code_of(&while_closing),
            Some(ErrorCode::LimitReached),
            "a new terminal took the place of one still closing"
        );
        assert!(after_close.is_ok(), "{after_close:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_folder_whose_name_windows_would_rewrite_should_not_start_a_shell_elsewhere() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        // `name.` exists as itself only through a `\\?\` path; the ordinary spelling of the
        // same text loses the dot and means the folder `name` next to it.
        let other = dir.path().join("name");
        std::fs::create_dir(&other).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(other.join("other-folder-marker.txt"), "x")
            .unwrap_or_else(|e| panic!("{e}"));
        let checked = PathBuf::from(format!(r"\\?\{}\name.", dir.path().display()));
        std::fs::create_dir(&checked).unwrap_or_else(|e| panic!("{e}"));
        let terminals = Terminals::new(settings(4, 16));
        let opened = open_cmd(&terminals, "s1", &checked, probe(1, 1000)).await;
        let mut seen = String::new();
        if let Ok(info) = &opened {
            terminals.input(&info.id, "dir /b\r").ok();
            tokio::time::sleep(Duration::from_millis(1500)).await;
            if let Some(screen) = terminals.get(&info.id).ok().and_then(|t| t.live()) {
                seen = screen.lines.iter().map(navak_term::Line::text).collect();
            }
        }
        terminals.close_all().await;
        let _ = std::fs::remove_dir(&checked);

        assert!(
            opened.is_err(),
            "the shell started in another folder than the one checked: {seen}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_folder_turned_into_a_junction_while_the_terminal_starts_should_be_refused() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = dir.path().join("root");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&root).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir(&elsewhere).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(elsewhere.join("outside-marker.txt"), "x").unwrap_or_else(|e| panic!("{e}"));
        let terminals = Terminals::new(settings(4, 16));
        let converted = Arc::new(AtomicBool::new(false));
        {
            let (root, elsewhere, converted) =
                (root.clone(), elsewhere.clone(), Arc::clone(&converted));
            // The empty folder, held open, gets a mount point in place: same folder, other
            // destination.
            *lock(&terminals.before_spawn) = Some(Box::new(move || {
                if navak_win::junction::mount_existing(&root, &elsewhere).is_ok() {
                    converted.store(true, Ordering::SeqCst);
                }
            }));
        }
        let opened = open_cmd(&terminals, "s1", &root, probe(1, 1000)).await;
        let mut seen = String::new();
        if let Ok(info) = &opened {
            terminals.input(&info.id, "dir /b\r").ok();
            tokio::time::sleep(Duration::from_millis(1500)).await;
            if let Some(screen) = terminals.get(&info.id).ok().and_then(|t| t.live()) {
                seen = screen.lines.iter().map(navak_term::Line::text).collect();
            }
        }
        terminals.close_all().await;
        let _ = navak_win::junction::remove(&root);

        assert!(
            converted.load(Ordering::SeqCst),
            "the folder was not changed"
        );
        assert!(
            opened.is_err(),
            "the shell started behind a folder turned into a junction: {seen}"
        );
    }

    #[test]
    fn a_densely_styled_screen_of_the_largest_size_should_go_in_pages_that_fit_a_frame() {
        use std::fmt::Write as _;
        let mut screen = navak_term::Screen::new(MAX_TERMINAL_COLUMNS, MAX_TERMINAL_ROWS, 0);
        // Every cell its own style and a character JSON escapes.
        let mut text = String::new();
        for row in 0..MAX_TERMINAL_ROWS {
            for col in 0..MAX_TERMINAL_COLUMNS {
                let (r, g, b) = (col % 256, row % 256, (col + row) % 256);
                let _ = write!(
                    text,
                    "\x1b[1;2;3;4;7;8;9;38;2;{r};{g};{b};48;2;{b};{g};{r}m\""
                );
            }
        }
        screen.advance(text.as_bytes());
        let base = screen.snapshot();
        let mut lines = Vec::new();
        let mut pages = 0;
        let mut start = 0;
        loop {
            let (page, next) = screen_page(&base, start);
            let size = serde_json::to_vec(&page).map_or(usize::MAX, |json| json.len());
            assert!(
                size + MAX_HISTORY_BYTES + 64 * 1024 <= navak_ipc::DEFAULT_MAX_FRAME_BYTES,
                "rows from {start} take {} KiB, more than a reply can carry",
                size / 1024
            );
            assert!(!page.is_empty());
            lines.extend(page);
            pages += 1;
            match next {
                Some(next) => start = next,
                None => break,
            }
            assert!(pages < 1_000);
        }

        assert_eq!(lines, base.lines.iter().map(wire_line).collect::<Vec<_>>());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_exited_unwatched_terminal_should_be_swept_and_the_sweep_should_end() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let terminals = Terminals::new(settings(4, 16));
        let watcher = probe(1, 1000);
        let info = open_cmd(&terminals, "s1", dir.path(), Arc::clone(&watcher))
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
        terminals
            .input(&info.id, "exit 3\r")
            .unwrap_or_else(|e| panic!("{e:?}"));
        wait_for("the exit", || {
            lock(&watcher.events)
                .iter()
                .any(|e| matches!(e, Event::TerminalExited { code: 3, .. }))
        })
        .await;
        // Still watched: it stays past the idle time.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let kept = terminals.counts().0;
        terminals
            .unsubscribe(&info.id, ConnectionId(1))
            .unwrap_or_else(|e| panic!("{e:?}"));
        wait_for("the sweep", || terminals.counts().0 == 0).await;
        wait_for("the sweep to end", || !terminals.state().sweeping).await;

        assert_eq!(kept, 1);
    }
}
