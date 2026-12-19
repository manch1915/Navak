//! What the notification-area icon asks of the window.
//!
//! The engine's icon writes one line (`open`, `session <id>` or
//! `new-session`) into `<data>/window-request.<key>.txt`, the key naming the
//! engine's pipe ([`request_file_name`]), and then either asks the running
//! window to show itself (`navak_win::single_instance::request_show`) or
//! starts the window. The window takes the file when it starts and on every
//! request to show itself.
//!
//! The file is untrusted input: anyone who can write the data folder can
//! write it. It is read up to [`MAX_REQUEST_BYTES`], only its first line
//! counts, a session id is limited to the characters of real ids, and nothing
//! in it is ever used as a path. Anything else is read as `open`, which only
//! shows the window.
//!
//! [`serve`] carries the requests out in the window; everything here works
//! without it and is tested on its own.

pub mod serve;

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use navak_core::model::SessionId;

/// The start of the request file's name; the scope's key follows.
const REQUEST_PREFIX: &str = "window-request.";

/// What the file is renamed to while it is read gets this after its name,
/// so a request the engine writes meanwhile stays for the next read.
const TAKEN_SUFFIX: &str = ".taken";

/// The name of the request file of the window of `scope` (the engine's
/// pipe). Engines on different pipes can share a data folder; each window
/// takes only its own engine's file.
///
/// The key is the one the scope's single-instance names end with
/// (`navak_win::single_instance::names`): letters, digits, `-`, `_` and `.`
/// and a hash of the whole scope, so nothing in the scope makes it a path.
/// The engine derives the same name.
pub fn request_file_name(scope: &str) -> String {
    let names = navak_win::single_instance::names(scope);
    let last = names.mutex.rsplit('\\').next().unwrap_or_default();
    let key: String = last
        .trim_start_matches("Navak.Window.")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{REQUEST_PREFIX}{key}.txt")
}

/// The request file of one window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestFile {
    path: PathBuf,
}

impl RequestFile {
    /// The file of the window of `scope` in `data_dir`.
    pub fn new(data_dir: &Path, scope: &str) -> Self {
        Self {
            path: data_dir.join(request_file_name(scope)),
        }
    }

    /// Where it is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn taken(&self) -> PathBuf {
        let mut taken = self.path.clone().into_os_string();
        taken.push(TAKEN_SUFFIX);
        PathBuf::from(taken)
    }
}

/// The longest request file that is read; longer ones count as `open`.
pub const MAX_REQUEST_BYTES: u64 = 256;

/// The longest session id accepted. Real ids are 36-character UUIDs.
const MAX_ID_CHARS: usize = 128;

/// How long a request waits for the session list before it is given up.
pub const APPLY_WAIT: Duration = Duration::from_secs(30);

/// How often a waiting request looks at the session list again.
pub const APPLY_RETRY: Duration = Duration::from_millis(100);

/// How long after asking to come to the front the window checks whether it
/// did; if not, Windows refused and the taskbar button flashes instead.
pub const RAISE_CHECK: Duration = Duration::from_millis(500);

/// What the window should show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowRequest {
    /// Just the window, as it was.
    Open,
    /// This session.
    Session(SessionId),
    /// A new session.
    NewSession,
}

impl WindowRequest {
    /// Reads the file's text. Anything other than exactly one known line
    /// (blank lines aside) is [`Open`](Self::Open).
    pub fn parse(text: &str) -> Self {
        let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
        let (Some(line), None) = (lines.next(), lines.next()) else {
            return Self::Open;
        };
        match line {
            "open" => Self::Open,
            "new-session" => Self::NewSession,
            other => match other.strip_prefix("session ") {
                Some(id) if is_session_id(id) => Self::Session(SessionId(id.to_owned())),
                _ => Self::Open,
            },
        }
    }

    /// A short name for the window's diagnostic line; never the session id.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Session(_) => "session",
            Self::NewSession => "new-session",
        }
    }
}

/// Whether `id` looks like an engine session id: letters, digits, `-` and
/// `_`, not too long. Keeps separators, dots and control characters out.
fn is_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_ID_CHARS
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// Takes the request file `file` out of its folder and reads it. A missing,
/// unreadable, oversized or malformed file is [`WindowRequest::Open`].
///
/// Blocks on the disk: call it off the interface thread.
pub fn take(file: &RequestFile) -> WindowRequest {
    let path = file.path();
    let taken = file.taken();
    // Not a link or a folder someone put there: only the engine's own file,
    // and such a thing is left where it is.
    if !is_plain_file(path) {
        return WindowRequest::Open;
    }
    // Moving the file first claims exactly the request that is there now.
    // The engine replaces the file by renaming a finished one onto it, so a
    // newer request lands under the old name and waits for the next signal.
    if std::fs::rename(path, &taken).is_err() {
        return WindowRequest::Open;
    }
    let text = read_limited(&taken);
    // A leftover would only be read as `open` again, so a failure is harmless.
    let _ = std::fs::remove_file(&taken);
    text.map_or(WindowRequest::Open, |text| WindowRequest::parse(&text))
}

/// The file's text if it is a regular file of at most [`MAX_REQUEST_BYTES`]
/// in UTF-8.
fn read_limited(path: &Path) -> Option<String> {
    // Checked again: the file could have been swapped since it was moved.
    if !is_plain_file(path) {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_REQUEST_BYTES {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Whether `path` is a regular file itself, not a link or a folder.
fn is_plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

/// Where a request came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The file found when the window started: the window opens anyway.
    Start,
    /// A request to show the running window.
    Show,
}

impl Origin {
    /// The name in the window's diagnostic line.
    pub fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Show => "show",
        }
    }

    /// Whether the window should be brought to the front: only on a request
    /// to show itself, and never in runs that must leave focus alone.
    pub fn raises(self, focus_allowed: bool) -> bool {
        self == Self::Show && focus_allowed
    }
}

/// The diagnostic line the window prints for each request it takes:
/// `WINDOW_REQUEST <origin> <kind>`. Tests and scripts wait for it.
pub fn report_line(origin: Origin, request: &WindowRequest) -> String {
    format!("WINDOW_REQUEST {} {}", origin.name(), request.kind())
}

/// What the window did with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// Done: shown, the session opened, or the session is not in the list.
    Done,
    /// The session list is not in yet; try again later.
    NotYet,
}

/// A request that waits for the session list.
#[derive(Debug, Clone)]
pub struct Pending {
    request: WindowRequest,
    since: Instant,
}

impl Pending {
    /// Starts waiting at `now`.
    pub fn new(request: WindowRequest, now: Instant) -> Self {
        Self {
            request,
            since: now,
        }
    }

    /// The request.
    pub fn request(&self) -> &WindowRequest {
        &self.request
    }

    /// Whether to try again at `now` after `applied`: only while the list is
    /// not in and [`APPLY_WAIT`] has not passed.
    pub fn retry(&self, applied: Applied, now: Instant) -> bool {
        applied == Applied::NotYet && now.duration_since(self.since) < APPLY_WAIT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCOPE: &str = r"\\.\pipe\navak-test";

    fn file(dir: &Path) -> RequestFile {
        RequestFile::new(dir, SCOPE)
    }

    #[test]
    fn the_three_engine_lines_are_read() {
        assert_eq!(WindowRequest::parse("open\n"), WindowRequest::Open);
        assert_eq!(
            WindowRequest::parse("new-session\n"),
            WindowRequest::NewSession
        );
        assert_eq!(
            WindowRequest::parse("session 0f1e2d3c-aaaa-4bbb-8ccc-123456789abc\n"),
            WindowRequest::Session(SessionId("0f1e2d3c-aaaa-4bbb-8ccc-123456789abc".to_owned()))
        );
        assert_eq!(
            WindowRequest::parse("\r\n  session s1  \r\n\r\n"),
            WindowRequest::Session(SessionId("s1".to_owned()))
        );
    }

    #[test]
    fn anything_else_only_opens_the_window() {
        let long = format!("session {}", "a".repeat(MAX_ID_CHARS + 1));
        for text in [
            "",
            "   \n",
            "OPEN",
            "close",
            "session",
            "session ",
            r"session ..\..\Windows",
            "session C:/x",
            "session a b",
            "session a\u{0}b",
            "session ид",
            "open\nnew-session",
            "session s1\nsession s2",
            long.as_str(),
        ] {
            assert_eq!(WindowRequest::parse(text), WindowRequest::Open, "{text:?}");
        }
    }

    #[test]
    fn the_report_names_the_kind_and_never_the_session() {
        let line = report_line(
            Origin::Show,
            &WindowRequest::Session(SessionId("secret-id-7".to_owned())),
        );
        assert_eq!(line, "WINDOW_REQUEST show session");
        assert_eq!(
            report_line(Origin::Start, &WindowRequest::NewSession),
            "WINDOW_REQUEST start new-session"
        );
    }

    #[test]
    fn taking_the_file_reads_it_once_and_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(file(dir.path()).path(), "session abc\n").unwrap();

        let first = take(&file(dir.path()));
        let second = take(&file(dir.path()));

        assert_eq!(first, WindowRequest::Session(SessionId("abc".to_owned())));
        assert_eq!(second, WindowRequest::Open);
        assert!(!file(dir.path()).path().exists());
        assert!(!file(dir.path()).taken().exists());
    }

    #[test]
    fn a_missing_file_or_folder_is_open() {
        let dir = tempfile::tempdir().unwrap();

        assert_eq!(take(&file(dir.path())), WindowRequest::Open);
        assert_eq!(
            take(&file(&dir.path().join("no-such"))),
            WindowRequest::Open
        );
    }

    #[test]
    fn an_oversized_or_binary_file_is_open_and_still_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(dir.path()).path().to_path_buf();
        let mut big = b"new-session\n".to_vec();
        big.resize(usize::try_from(MAX_REQUEST_BYTES).unwrap() + 1, b' ');
        std::fs::write(&path, &big).unwrap();

        assert_eq!(take(&file(dir.path())), WindowRequest::Open);
        assert!(!path.exists());

        std::fs::write(&path, [0xff, 0xfe, b'o', b'p']).unwrap();
        assert_eq!(take(&file(dir.path())), WindowRequest::Open);
        assert!(!path.exists());
    }

    #[test]
    fn a_file_at_the_limit_is_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut text = "new-session\n".to_owned();
        text.push_str(&" ".repeat(usize::try_from(MAX_REQUEST_BYTES).unwrap() - text.len()));
        std::fs::write(file(dir.path()).path(), &text).unwrap();

        assert_eq!(take(&file(dir.path())), WindowRequest::NewSession);
    }

    #[test]
    fn a_folder_in_place_of_the_file_is_open_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(file(dir.path()).path()).unwrap();

        assert_eq!(take(&file(dir.path())), WindowRequest::Open);
        assert!(file(dir.path()).path().is_dir());
        assert!(!file(dir.path()).taken().exists());
    }

    #[test]
    fn a_window_takes_only_the_request_of_its_own_engine() {
        let dir = tempfile::tempdir().unwrap();
        let other = RequestFile::new(dir.path(), r"\\.\pipe\navak-test-other");
        std::fs::write(other.path(), "session b1\n").unwrap();

        assert_eq!(
            take(&file(dir.path())),
            WindowRequest::Open,
            "the window took another engine's request"
        );
        assert!(other.path().exists());
        assert_eq!(
            take(&other),
            WindowRequest::Session(SessionId("b1".to_owned()))
        );
    }

    #[test]
    fn the_file_is_named_as_the_engine_names_it() {
        // The engine's icon derives the same name: both sides pin this value.
        assert_eq!(
            request_file_name(SCOPE),
            "window-request.navak-test.4acd709e9c9426a9.txt"
        );
        let odd = request_file_name(r"\\.\pipe\..\..\x/y:z");
        assert!(odd.starts_with(REQUEST_PREFIX), "{odd}");
        assert!(!odd.contains(['\\', '/', ':']), "{odd}");
    }

    #[test]
    fn only_a_request_to_show_raises_and_only_when_focus_is_allowed() {
        assert!(Origin::Show.raises(true));
        assert!(!Origin::Show.raises(false));
        assert!(!Origin::Start.raises(true));
    }

    #[test]
    fn a_pending_request_retries_until_the_list_is_in_or_the_wait_is_over() {
        let start = Instant::now();
        let pending = Pending::new(WindowRequest::NewSession, start);

        assert!(pending.retry(Applied::NotYet, start + APPLY_RETRY));
        assert!(!pending.retry(Applied::Done, start + APPLY_RETRY));
        assert!(!pending.retry(Applied::NotYet, start + APPLY_WAIT));
        assert_eq!(pending.request(), &WindowRequest::NewSession);
    }
}
