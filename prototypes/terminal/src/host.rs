//! One terminal session: a program on a pseudoconsole, its output parsed into an
//! `alacritty_terminal` grid. Reader and writer are separate threads, the console is closed
//! from a third thread (never the reader), as ConPTY on Windows 10 requires.

use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

use crate::conpty::{Api, Console, Job};
use crate::procs;

#[derive(Clone, Copy)]
pub struct Size {
    pub columns: usize,
    pub rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.columns
    }
}

#[derive(Clone, Default)]
pub struct Replies(Arc<Mutex<Vec<u8>>>);

impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event {
            lock(&self.0).extend_from_slice(text.as_bytes());
        }
    }
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Grid {
    pub term: Term<Replies>,
    parser: Processor<StdSyncHandler>,
    replies: Replies,
}

impl Grid {
    fn advance(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.parser.advance(&mut self.term, bytes);
        self.flush_sync(false);
        std::mem::take(&mut *lock(&self.replies.0))
    }

    /// Applies output held back by a synchronized update once its deadline passed (or now).
    fn flush_sync(&mut self, force: bool) {
        let due = self
            .parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|deadline| deadline <= Instant::now());
        if (force || due) && self.parser.sync_bytes_count() > 0 {
            self.parser.stop_sync(&mut self.term);
        }
    }

    /// Visible rows as text (wide-char spacers skipped), trailing blanks trimmed.
    pub fn lines(&self) -> Vec<String> {
        let grid = self.term.grid();
        (0..self.term.screen_lines())
            .map(|r| {
                let row = &grid[Line(r as i32)];
                let mut s = String::new();
                for c in 0..self.term.columns() {
                    let cell = &row[Column(c)];
                    if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                        continue;
                    }
                    s.push(cell.c);
                    if let Some(z) = cell.zerowidth() {
                        s.extend(z);
                    }
                }
                s.trim_end().to_owned()
            })
            .collect()
    }

    pub fn text(&self) -> String {
        self.lines().join("\n")
    }

    pub fn contains(&self, needle: &str) -> bool {
        self.lines().iter().any(|l| l.contains(needle))
    }

    pub fn count(&self, needle: &str) -> usize {
        self.lines().iter().filter(|l| l.contains(needle)).count()
    }

    /// The cell at (row, column) of the screen.
    pub fn cell(&self, row: usize, column: usize) -> Cell {
        self.term.grid()[Line(row as i32)][Column(column)].clone()
    }

    /// Screen position (row, grid column) of the first occurrence of `needle`'s first char
    /// on a row whose text contains `needle`.
    pub fn find(&self, needle: &str) -> Option<(usize, usize)> {
        (0..self.term.screen_lines()).find_map(|r| self.find_in_row(r, needle))
    }

    /// Like [`Self::find`], skipping rows that hold the typed command (`emit`).
    pub fn find_out(&self, needle: &str) -> Option<(usize, usize)> {
        let lines = self.lines();
        (0..self.term.screen_lines())
            .filter(|r| !lines[*r].contains("emit"))
            .find_map(|r| self.find_in_row(r, needle))
    }

    /// (row, grid column) of `needle` in screen row `r`.
    pub fn find_in_row(&self, r: usize, needle: &str) -> Option<(usize, usize)> {
        let first = needle.chars().next()?;
        let grid = self.term.grid();
        let text = self.lines().into_iter().nth(r)?;
        let byte = text.find(needle)?;
        // The char index of the match in the text, then walk the cells to its column.
        let index = text[..byte].chars().count();
        let mut seen = 0;
        for c in 0..self.term.columns() {
            let cell = &grid[Line(r as i32)][Column(c)];
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            if seen == index && cell.c == first {
                return Some((r, c));
            }
            seen += 1 + cell.zerowidth().map_or(0, <[char]>::len);
        }
        None
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    pub fn size(&self) -> (usize, usize) {
        (self.term.columns(), self.term.screen_lines())
    }
}

struct Shared {
    grid: Mutex<Grid>,
    changed: Condvar,
    eof: AtomicBool,
    bytes: AtomicU64,
    /// Nanoseconds from session start to the first output byte, 0 = none yet.
    first_byte_ns: AtomicU64,
}

pub struct Session {
    shared: Arc<Shared>,
    input: Option<Sender<Vec<u8>>>,
    console: Arc<Mutex<Option<Console>>>,
    job: Job,
    process: OwnedHandle,
    pub pid: u32,
    pub host: Option<(u32, OwnedHandle)>,
    pub created_in: Duration,
    started: Instant,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
}

#[derive(Debug, Default, Clone)]
pub struct CloseReport {
    pub child_exited: bool,
    pub console_closed_ms: Option<u128>,
    pub reader_eof: bool,
    pub host_gone: bool,
    pub hosts_left: usize,
}

impl Session {
    pub fn open(api: Api, command_line: &str, cwd: Option<&Path>, columns: u16, rows: u16) -> io::Result<Self> {
        let before: Vec<u32> = procs::our_hosts().iter().map(|p| p.pid).collect();
        let started = Instant::now();
        let job = Job::new()?;
        let (console, pipes) = Console::new(api, columns, rows)?;
        let created_in = started.elapsed();
        let (process, pid) = console.spawn(command_line, cwd, &job)?;
        let host = procs::our_hosts()
            .into_iter()
            .find(|p| !before.contains(&p.pid))
            .and_then(|p| procs::open(p.pid).map(|h| (p.pid, h)));
        let size = Size { columns: usize::from(columns), rows: usize::from(rows) };
        let replies = Replies::default();
        let config = Config { scrolling_history: 2000, ..Config::default() };
        let shared = Arc::new(Shared {
            grid: Mutex::new(Grid {
                term: Term::new(config, &size, replies.clone()),
                parser: Processor::new(),
                replies,
            }),
            changed: Condvar::new(),
            eof: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            first_byte_ns: AtomicU64::new(0),
        });
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let mut pipe_in: File = pipes.input;
        let writer = thread::spawn(move || {
            for bytes in rx {
                if pipe_in.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        let reader = {
            let shared = Arc::clone(&shared);
            let tx = tx.clone();
            let mut out: File = pipes.output;
            thread::spawn(move || {
                let mut buf = vec![0_u8; 64 * 1024];
                loop {
                    match out.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if shared.first_byte_ns.load(Ordering::Acquire) == 0 {
                                let ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX).max(1);
                                shared.first_byte_ns.store(ns, Ordering::Release);
                            }
                            shared.bytes.fetch_add(n as u64, Ordering::AcqRel);
                            let reply = lock(&shared.grid).advance(&buf[..n]);
                            if !reply.is_empty() {
                                tx.send(reply).ok();
                            }
                            shared.changed.notify_all();
                        }
                    }
                }
                shared.eof.store(true, Ordering::Release);
                shared.changed.notify_all();
            })
        };
        Ok(Self {
            shared,
            input: Some(tx),
            console: Arc::new(Mutex::new(Some(console))),
            job,
            process,
            pid,
            host,
            created_in,
            started,
            reader: Some(reader),
            writer: Some(writer),
        })
    }

    pub fn write(&self, bytes: &[u8]) {
        if let Some(tx) = &self.input {
            tx.send(bytes.to_vec()).ok();
        }
    }

    /// Types `text` one char at a time with a short gap, like a person (PSReadLine and TUIs
    /// handle that better than one big paste).
    pub fn type_text(&self, text: &str) {
        for c in text.chars() {
            let mut b = [0_u8; 4];
            self.write(c.encode_utf8(&mut b).as_bytes());
            thread::sleep(Duration::from_millis(4));
        }
    }

    pub fn resize(&self, columns: u16, rows: u16) -> io::Result<()> {
        if let Some(c) = lock(&self.console).as_ref() {
            c.resize(columns, rows)?;
        }
        lock(&self.shared.grid).term.resize(Size { columns: usize::from(columns), rows: usize::from(rows) });
        Ok(())
    }

    pub fn first_byte(&self) -> Option<Duration> {
        match self.shared.first_byte_ns.load(Ordering::Acquire) {
            0 => None,
            ns => Some(Duration::from_nanos(ns)),
        }
    }

    pub fn since_start(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn bytes(&self) -> u64 {
        self.shared.bytes.load(Ordering::Acquire)
    }

    /// Runs `f` on the grid (pending synchronized output applied first).
    pub fn with<R>(&self, f: impl FnOnce(&Grid) -> R) -> R {
        let mut g = lock(&self.shared.grid);
        g.flush_sync(false);
        f(&g)
    }

    /// Waits until `pred` holds on the grid or `timeout` passes; true if it held.
    pub fn wait_for(&self, timeout: Duration, mut pred: impl FnMut(&Grid) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut g = lock(&self.shared.grid);
        loop {
            g.flush_sync(false);
            if pred(&g) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline || self.shared.eof.load(Ordering::Acquire) {
                g.flush_sync(true);
                return pred(&g);
            }
            // Wake on new output, or every 100 ms for synchronized-update deadlines.
            let step = (deadline - now).min(Duration::from_millis(100));
            g = self.shared.changed.wait_timeout(g, step).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Waits until no output arrived for `quiet`, at most `timeout`; true if it got quiet.
    pub fn wait_quiet(&self, quiet: Duration, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut last = self.bytes();
        let mut since = Instant::now();
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
            let now = self.bytes();
            if now != last {
                last = now;
                since = Instant::now();
            } else if since.elapsed() >= quiet {
                return true;
            }
        }
        false
    }

    pub fn child_exited(&self, timeout: Duration) -> bool {
        procs::wait(&self.process, timeout)
    }

    /// Closes the session. `graceful`: the program was asked to exit already; wait for it
    /// first. Otherwise (or if it does not exit) kill the job.
    pub fn close(mut self, graceful: bool) -> CloseReport {
        let mut report = CloseReport::default();
        report.child_exited = graceful && procs::wait(&self.process, Duration::from_secs(10));
        if !report.child_exited {
            self.job.terminate();
            procs::wait(&self.process, Duration::from_secs(5));
        }
        self.input = None;
        // Close the console on its own thread and give it 10 s: a hang here is a finding.
        let console = Arc::clone(&self.console);
        let (done_tx, done_rx) = mpsc::channel();
        let t0 = Instant::now();
        thread::spawn(move || {
            drop(lock(&console).take());
            done_tx.send(()).ok();
        });
        if done_rx.recv_timeout(Duration::from_secs(10)).is_ok() {
            report.console_closed_ms = Some(t0.elapsed().as_millis());
        }
        if let Some(reader) = self.reader.take() {
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                reader.join().ok();
                tx.send(()).ok();
            });
            report.reader_eof = rx.recv_timeout(Duration::from_secs(10)).is_ok();
        }
        if let Some(writer) = self.writer.take() {
            // The writer ends once every sender (ours and the reader's) is gone.
            if report.reader_eof {
                writer.join().ok();
            }
        }
        report.host_gone = match &self.host {
            Some((_, h)) => procs::wait(h, Duration::from_secs(5)),
            None => true,
        };
        report.hosts_left = procs::our_hosts().len();
        report
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.job.terminate();
    }
}
