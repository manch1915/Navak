//! A terminal session: a program on a pseudoconsole, its parsed screen, and change events.
//!
//! Four threads per session, each blocking on one thing only, so no pipe can stall another:
//!
//! - **reader** reads the output pipe and parses it into the [`Screen`]; terminal replies go
//!   to the writer. It ends at end of file, which comes once the pseudoconsole is closed.
//! - **writer** writes queued input into the input pipe. It ends when every sender is gone or
//!   the pipe breaks.
//! - **waiter** waits for the program to exit, then closes the pseudoconsole (this thread is
//!   never the reader, as ConPTY requires on Windows 10), waits for the reader to drain the
//!   last frame, and records the exit code.
//! - **notifier** turns "the screen changed" into at most one [`TermEvent::Changed`] per
//!   interval, then sends [`TermEvent::Exited`] last.
//!
//! The program and everything it starts run in a job object of their own; closing the session
//! terminates the job, which ends the waiter, then the reader, then the rest.

use std::fs::File;
use std::io::{Read as _, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use navak_win::Job;
use navak_win::pty::{Conpty, ConptyVariant, PseudoConsole, PtyProcess, PtySize};

use crate::Error;
use crate::screen::{DEFAULT_HISTORY_LINES, Line, MIN_COLUMNS, Screen, Snapshot};

/// Exit code given to the program's tree when the session is closed while it runs.
const CLOSED_EXIT_CODE: u32 = 1;

/// Bytes read from the output pipe at a time.
const READ_CHUNK: usize = 64 * 1024;

/// What a session reports to its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermEvent {
    /// The screen changed since the last event; take a [`Session::snapshot`].
    Changed,
    /// The program exited (or was killed by [`Session::close`]) and all its output is on the
    /// screen. Always the last event.
    Exited {
        /// The program's exit code.
        code: u32,
    },
}

/// How to start a session.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    /// Program to run; [`default_shell`] when `None`.
    pub program: Option<PathBuf>,
    /// Its arguments.
    pub args: Vec<String>,
    /// Working directory; the caller's when `None`.
    pub cwd: Option<PathBuf>,
    /// Screen width in columns (at least 1).
    pub columns: u16,
    /// Screen height in rows (at least 1).
    pub rows: u16,
    /// Scrollback lines kept.
    pub history_lines: usize,
    /// Shortest time between two [`TermEvent::Changed`].
    pub min_event_interval: Duration,
    /// ConPTY to run on; [`Conpty::preferred`] (the shipped one when present and intact, else
    /// the system one) when `None`.
    pub conpty: Option<Conpty>,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            program: None,
            args: Vec::new(),
            cwd: None,
            columns: 120,
            rows: 30,
            history_lines: DEFAULT_HISTORY_LINES,
            min_event_interval: Duration::from_millis(16),
            conpty: None,
        }
    }
}

/// The user's shell: Windows PowerShell when present (the shell Windows Terminal opens by
/// default), otherwise `%ComSpec%`, otherwise `cmd.exe`, with the arguments it should get.
pub fn default_shell() -> (PathBuf, Vec<String>) {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let powershell = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if powershell.is_file() {
            return (powershell, vec!["-NoLogo".to_owned()]);
        }
    }
    let cmd = std::env::var_os("ComSpec").map_or_else(|| PathBuf::from("cmd.exe"), PathBuf::from);
    (cmd, Vec::new())
}

/// State shared by the session and its threads.
struct Shared {
    screen: Mutex<Screen>,
    /// `None` once the waiter has closed it.
    console: Mutex<Option<PseudoConsole>>,
    events: Mutex<EventState>,
    wake: Condvar,
}

#[derive(Default)]
struct EventState {
    dirty: bool,
    /// Set once by the waiter, after the last output is parsed.
    exit_code: Option<u32>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn mark_dirty(&self) {
        lock(&self.events).dirty = true;
        self.wake.notify_one();
    }
}

/// Input queued for the program and not yet written to it, user input and terminal replies
/// together: a program that stops reading its input cannot make the queue grow past this.
pub const MAX_QUEUED_INPUT_BYTES: usize = 1024 * 1024;

/// The queue to the writer thread, counting the bytes in it.
#[derive(Clone)]
struct Input {
    tx: Sender<Vec<u8>>,
    queued: Arc<AtomicUsize>,
}

impl Input {
    fn new() -> (Self, Receiver<Vec<u8>>, Arc<AtomicUsize>) {
        let (tx, rx) = mpsc::channel();
        let queued = Arc::new(AtomicUsize::new(0));
        (
            Self {
                tx,
                queued: Arc::clone(&queued),
            },
            rx,
            queued,
        )
    }

    /// Queues `bytes`, in order after what is queued; [`Error::Full`] when they would take
    /// the queue past [`MAX_QUEUED_INPUT_BYTES`].
    fn send(&self, bytes: Vec<u8>) -> Result<(), Error> {
        let len = bytes.len();
        let mut queued = self.queued.load(Ordering::Acquire);
        loop {
            let total = queued
                .checked_add(len)
                .filter(|total| *total <= MAX_QUEUED_INPUT_BYTES)
                .ok_or(Error::Full)?;
            match self.queued.compare_exchange_weak(
                queued,
                total,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(now) => queued = now,
            }
        }
        self.tx.send(bytes).map_err(|_| {
            self.queued.fetch_sub(len, Ordering::AcqRel);
            Error::Closed
        })
    }
}

/// A running terminal session. Dropping it closes it, like [`Session::close`].
pub struct Session {
    shared: Arc<Shared>,
    input: Option<Input>,
    job: Job,
    pid: u32,
    conpty: ConptyVariant,
    threads: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("pid", &self.pid)
            .field("conpty", &self.conpty)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Starts the program on a new pseudoconsole. `on_event` is called from a session thread;
    /// it should hand the event on and return, not do long work.
    ///
    /// # Errors
    ///
    /// [`Error::Windows`] if the job, the pseudoconsole or the process cannot be created
    /// (a missing program, for example); [`Error::Thread`] if a thread cannot be started.
    pub fn open(
        options: SessionOptions,
        on_event: impl FnMut(TermEvent) + Send + 'static,
    ) -> Result<Self, Error> {
        let (program, args) = match options.program {
            Some(program) => (program, options.args),
            None => default_shell(),
        };
        let size = PtySize {
            columns: options.columns.max(MIN_COLUMNS),
            rows: options.rows.max(1),
        };
        let job = Job::new()?;
        let conpty = options.conpty.unwrap_or_else(Conpty::preferred);
        let (console, pipes) = PseudoConsole::with_conpty(conpty, size)?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let process = match console.spawn(&program, &args, options.cwd.as_deref(), &job) {
            Ok(process) => process,
            Err(error) => {
                // No program is attached, and with our end of the output pipe closed first
                // the console has nobody to wait for: dropping it cannot block.
                drop(pipes);
                drop(console);
                return Err(error.into());
            }
        };
        let pid = process.pid();
        let shared = Arc::new(Shared {
            screen: Mutex::new(Screen::new(size.columns, size.rows, options.history_lines)),
            console: Mutex::new(Some(console)),
            events: Mutex::new(EventState::default()),
            wake: Condvar::new(),
        });
        let (input, queue, queued) = Input::new();

        let mut session = Self {
            shared: Arc::clone(&shared),
            input: Some(input.clone()),
            job,
            pid,
            conpty: conpty.variant(),
            threads: Vec::new(),
        };
        // From here on a failure drops `session`, which kills the job and joins what started.
        session
            .threads
            .push(spawn_named("navak-term-write", move || {
                write_loop(pipes.input, queue, &queued);
            })?);
        let reader = {
            let shared = Arc::clone(&shared);
            spawn_named("navak-term-read", move || {
                read_loop(pipes.output, &shared, &input);
            })
        };
        let waiter = reader.and_then(|reader| {
            let shared = Arc::clone(&shared);
            spawn_named("navak-term-wait", move || {
                wait_loop(&process, reader, &shared);
            })
        });
        match waiter {
            Ok(waiter) => session.threads.push(waiter),
            Err(error) => {
                // No waiter runs, so nobody else would close the console and end the reader.
                session.job.terminate(CLOSED_EXIT_CODE).ok();
                drop(lock(&shared.console).take());
                return Err(error);
            }
        }
        let interval = options.min_event_interval;
        session
            .threads
            .push(spawn_named("navak-term-notify", move || {
                notify_loop(&shared, interval, on_event);
            })?);
        Ok(session)
    }

    /// Process id of the program.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Which ConPTY the session runs on.
    pub fn conpty(&self) -> ConptyVariant {
        self.conpty
    }

    /// Sends input to the program: UTF-8 text and VT key sequences (`\r` for Enter,
    /// `\x03` for Ctrl+C, `\x1b[A` for Up).
    ///
    /// # Errors
    ///
    /// [`Error::Closed`] once the session no longer takes input.
    pub fn write(&self, bytes: &[u8]) -> Result<(), Error> {
        let input = self.input.as_ref().ok_or(Error::Closed)?;
        input.send(bytes.to_vec())
    }

    /// Changes the screen size of the program and of the parsed screen.
    ///
    /// # Errors
    ///
    /// [`Error::Windows`] if ConPTY refuses the size; [`Error::Closed`] after the program
    /// exited.
    pub fn resize(&self, columns: u16, rows: u16) -> Result<(), Error> {
        let (columns, rows) = (columns.max(MIN_COLUMNS), rows.max(1));
        {
            let console = lock(&self.shared.console);
            let console = console.as_ref().ok_or(Error::Closed)?;
            console.resize(PtySize { columns, rows })?;
        }
        lock(&self.shared.screen).resize(columns, rows);
        self.shared.mark_dirty();
        Ok(())
    }

    /// The visible screen now.
    pub fn snapshot(&self) -> Snapshot {
        lock(&self.shared.screen).snapshot()
    }

    /// Scrollback lines, see [`Screen::history`].
    pub fn history(&self, start: usize, count: usize) -> Vec<Line> {
        lock(&self.shared.screen).history(start, count)
    }

    /// The program's exit code once it has exited and its output is parsed.
    pub fn exit_code(&self) -> Option<u32> {
        lock(&self.shared.events).exit_code
    }

    /// Kills the program and everything it started, waits for the session threads, and
    /// returns the exit code (the program's own if it had already exited).
    pub fn close(mut self) -> Option<u32> {
        self.shutdown();
        self.exit_code()
    }

    fn shutdown(&mut self) {
        self.input = None;
        // An error means the job is already empty or gone; the waiter ends either way.
        self.job.terminate(CLOSED_EXIT_CODE).ok();
        for thread in self.threads.drain(..) {
            // A panicked session thread has nothing left to clean up.
            thread.join().ok();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_named(name: &str, body: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>, Error> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(body)
        .map_err(Error::Thread)
}

fn write_loop(mut pipe: impl Write, queue: Receiver<Vec<u8>>, queued: &AtomicUsize) {
    for bytes in queue {
        let written = pipe.write_all(&bytes);
        queued.fetch_sub(bytes.len(), Ordering::AcqRel);
        if written.is_err() {
            break;
        }
    }
}

fn read_loop(mut pipe: File, shared: &Shared, replies: &Input) {
    let mut buffer = vec![0_u8; READ_CHUNK];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let reply = lock(&shared.screen).advance(&buffer[..read]);
                if !reply.is_empty() {
                    // The writer is gone only when the session is closing; a full queue means
                    // the program reads no input, so it would not read the reply either.
                    replies.send(reply).ok();
                }
                shared.mark_dirty();
            }
        }
    }
}

fn wait_loop(process: &PtyProcess, reader: JoinHandle<()>, shared: &Shared) {
    // A failed wait leaves nothing to wait for; treat it as an exit.
    let code = process
        .wait(None)
        .ok()
        .flatten()
        .unwrap_or(CLOSED_EXIT_CODE);
    // Closing may block until the console's last clients detach; the reader keeps draining
    // meanwhile, and the output pipe reaches end of file once the console is gone.
    let console = lock(&shared.console).take();
    drop(console);
    reader.join().ok();
    lock(&shared.screen).flush();
    let mut events = lock(&shared.events);
    events.dirty = true;
    events.exit_code = Some(code);
    drop(events);
    shared.wake.notify_one();
}

fn notify_loop(shared: &Shared, interval: Duration, mut on_event: impl FnMut(TermEvent)) {
    loop {
        let mut events = lock(&shared.events);
        while !events.dirty && events.exit_code.is_none() {
            events = shared
                .wake
                .wait(events)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if events.dirty {
            events.dirty = false;
            drop(events);
            on_event(TermEvent::Changed);
            // The rate limit: changes in the meantime collapse into the next event.
            thread::sleep(interval);
        } else if let Some(code) = events.exit_code {
            drop(events);
            on_event(TermEvent::Exited { code });
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_nobody_reads_should_be_refused_past_its_budget_and_keep_its_order() {
        let (input, queue, queued) = Input::new();
        let chunk = |n: u8| vec![n; 64 * 1024];
        let mut accepted = Vec::new();
        let mut refused = None;
        for n in 0..=u8::MAX {
            match input.send(chunk(n)) {
                Ok(()) => accepted.push(n),
                Err(error) => {
                    refused = Some(error);
                    break;
                }
            }
        }
        let held = queued.load(Ordering::Acquire);

        assert!(
            matches!(refused, Some(Error::Full)),
            "{} KiB were queued and none refused",
            held / 1024
        );
        assert!(held <= MAX_QUEUED_INPUT_BYTES, "{held}");
        // The writer takes one: room comes back, and what was taken came first.
        let mut written = Vec::new();
        let first = queue.recv().unwrap_or_default();
        queued.fetch_sub(first.len(), Ordering::AcqRel);
        written.push(first[0]);
        assert!(input.send(chunk(200)).is_ok());
        while let Ok(bytes) = queue.try_recv() {
            written.push(bytes[0]);
        }
        accepted.push(200);
        assert_eq!(written, accepted);
    }

    #[test]
    fn a_writer_that_writes_should_free_the_budget() {
        let (input, queue, queued) = Input::new();
        for _ in 0..16 {
            assert!(input.send(vec![b'x'; 64 * 1024]).is_ok());
            drop(input.clone());
        }
        drop(input);
        write_loop(std::io::sink(), queue, &queued);

        assert_eq!(queued.load(Ordering::Acquire), 0);
    }
}
