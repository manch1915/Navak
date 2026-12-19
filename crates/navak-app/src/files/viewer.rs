//! The read-only view of one file of the session's folder, without GPUI:
//! pages of `files.read` one after another up to [`VIEW_BYTES`], the lines
//! of the text, the cursor line, and a stub for what is not shown (a
//! binary file, a file the engine does not read, a refusal).
//!
//! The pages are read in turn, each asked for when the one before came, so
//! a large file never comes as one answer and never holds the link; past
//! [`VIEW_BYTES`] the viewer stops and says how much it shows. A binary
//! page is not kept: the stub needs only the size.

use navak_core::model::SessionId;
use navak_ipc::{FileContent, FileEncoding, FilesRead};

use super::Failure;
use crate::engine::{
    ActionError, FILES_REQUESTS, PanelOp, PanelReply, PanelRequest, RequestId, WORKTREE_REQUESTS,
};

/// Requests of the viewer are numbered from here, above the tree's.
pub const VIEWER_REQUESTS: u64 = FILES_REQUESTS + (WORKTREE_REQUESTS - FILES_REQUESTS) / 2;

/// Bytes asked for per page.
pub const READ_PAGE: u32 = 256 * 1024;

/// Text the viewer keeps at most: about 60 000 lines of code. Beyond, the
/// viewer says it shows the start and offers the external editor.
pub const VIEW_BYTES: u64 = 4 * 1024 * 1024;

/// What the viewer shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// The first page is being read.
    Loading,
    /// Text, maybe still growing.
    Text,
    /// A binary file of this many bytes: not shown.
    Binary(u64),
    /// The engine does not read a file this large.
    TooLarge,
    /// The read failed.
    Failed(Failure),
}

/// The viewer. See the module documentation.
#[derive(Debug)]
pub struct Viewer {
    session: Option<SessionId>,
    path: String,
    shown: Shown,
    text: String,
    starts: Vec<usize>,
    /// The offset to read next; `None` once the end came or the viewer
    /// stopped.
    next_offset: Option<u64>,
    len: u64,
    encoding: Option<FileEncoding>,
    lossy: bool,
    /// Stopped at [`VIEW_BYTES`] before the end.
    cut: bool,
    reading: Option<RequestId>,
    cursor: usize,
    next_request: u64,
    /// Bumped whenever the text changes, for the highlighting.
    revision: u64,
}

impl Default for Viewer {
    fn default() -> Self {
        Self::new()
    }
}

impl Viewer {
    /// Shows nothing.
    pub fn new() -> Self {
        Self {
            session: None,
            path: String::new(),
            shown: Shown::Loading,
            text: String::new(),
            starts: Vec::new(),
            next_offset: None,
            len: 0,
            encoding: None,
            lossy: false,
            cut: false,
            reading: None,
            cursor: 0,
            next_request: 0,
            revision: 0,
        }
    }

    /// Whether a request is the viewer's.
    pub fn owns(request: RequestId) -> bool {
        (VIEWER_REQUESTS..WORKTREE_REQUESTS).contains(&request.0)
    }

    /// Whether a file is open.
    pub fn is_open(&self) -> bool {
        self.session.is_some()
    }

    /// The file, from the session's folder.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The file's name.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// What shows.
    pub fn shown(&self) -> Shown {
        self.shown
    }

    /// The text read so far.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Where the lines start in [`Self::text`].
    pub fn starts(&self) -> &[usize] {
        &self.starts
    }

    /// Lines shown.
    pub fn line_count(&self) -> usize {
        if self.text.is_empty() {
            0
        } else {
            self.starts.len()
        }
    }

    /// Line `index`, without its ending.
    pub fn line(&self, index: usize) -> &str {
        crate::code::view::line_at(&self.text, &self.starts, index)
    }

    /// The file's size when it was opened.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the file is empty.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The file's encoding, once read.
    pub fn encoding(&self) -> Option<FileEncoding> {
        self.encoding
    }

    /// Some bytes were not valid in the encoding.
    pub fn lossy(&self) -> bool {
        self.lossy
    }

    /// The viewer stopped before the end of the file.
    pub fn cut(&self) -> bool {
        self.cut
    }

    /// A page is being read.
    pub fn reading(&self) -> bool {
        self.reading.is_some()
    }

    /// The whole file (up to the viewer's limit) is in.
    pub fn complete(&self) -> bool {
        self.reading.is_none() && self.shown == Shown::Text
    }

    /// The cursor line.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Changes whenever the text does.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn read(&mut self, offset: u64) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        self.next_request += 1;
        let request = RequestId(VIEWER_REQUESTS + self.next_request);
        self.reading = Some(request);
        Some(PanelRequest {
            request,
            op: PanelOp::FilesRead(FilesRead {
                session_id: session,
                path: self.path.clone(),
                offset: Some(offset),
                page_bytes: Some(READ_PAGE),
            }),
        })
    }

    /// Opens `path` of `session`: its first page is asked for.
    pub fn open(&mut self, session: SessionId, path: &str) -> Option<PanelRequest> {
        let next_request = self.next_request;
        *self = Self::new();
        self.next_request = next_request;
        self.session = Some(session);
        path.clone_into(&mut self.path);
        self.revision += 1;
        self.read(0)
    }

    /// Closes the file and forgets its text.
    pub fn close(&mut self) {
        let next_request = self.next_request;
        *self = Self::new();
        self.next_request = next_request;
    }

    /// Reads the file again from the start.
    pub fn reload(&mut self) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        let path = self.path.clone();
        self.open(session, &path)
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Option<PanelRequest> {
        if self.reading != Some(request) {
            return None;
        }
        self.reading = None;
        let page = match outcome {
            Ok(PanelReply::FilePage(page)) => page,
            Ok(PanelReply::FileRefused(crate::engine::FileRefusal::TooLarge)) => {
                self.shown = Shown::TooLarge;
                return None;
            }
            other => {
                let failure = Failure::of(other).unwrap_or(Failure::Action(ActionError::Failed));
                // A failure after some text keeps the text: it says so.
                if self.text.is_empty() {
                    self.shown = Shown::Failed(failure);
                } else {
                    self.cut = true;
                }
                return None;
            }
        };
        let navak_ipc::FilePage {
            len,
            next_offset,
            content,
            ..
        } = *page;
        self.len = len;
        match content {
            FileContent::Binary { .. } => {
                self.shown = Shown::Binary(len);
                self.text.clear();
                self.starts.clear();
                None
            }
            FileContent::Text {
                encoding,
                text,
                lossy,
            } => {
                self.shown = Shown::Text;
                self.encoding = Some(encoding);
                self.lossy |= lossy;
                self.append(&text);
                match next_offset {
                    Some(next) if (self.text.len() as u64) < VIEW_BYTES => {
                        self.next_offset = Some(next);
                        self.read(next)
                    }
                    Some(_) => {
                        self.cut = true;
                        self.next_offset = None;
                        None
                    }
                    None => {
                        self.next_offset = None;
                        None
                    }
                }
            }
        }
    }

    fn append(&mut self, page: &str) {
        let at = self.text.len();
        self.text.push_str(page);
        if self.starts.is_empty() {
            self.starts.push(0);
        }
        // A page that ended right after a newline: the line after it starts
        // with this page (a final newline opens no line of its own).
        if at > 0 && !page.is_empty() && self.text.as_bytes().get(at - 1) == Some(&b'\n') {
            self.starts.push(at);
        }
        // A line may run across pages: only line ends start lines.
        let len = self.text.len();
        self.starts.extend(
            page.match_indices('\n')
                .map(|(offset, _)| at + offset + 1)
                .filter(|&start| start < len),
        );
        self.revision += 1;
    }

    /// One line down or up.
    pub fn step(&mut self, forward: bool) {
        let last = self.line_count().saturating_sub(1);
        self.cursor = if forward {
            (self.cursor + 1).min(last)
        } else {
            self.cursor.saturating_sub(1)
        };
    }

    /// `lines` down or up.
    pub fn page(&mut self, forward: bool, lines: usize) {
        let last = self.line_count().saturating_sub(1);
        self.cursor = if forward {
            (self.cursor + lines).min(last)
        } else {
            self.cursor.saturating_sub(lines)
        };
    }

    /// The first or the last line.
    pub fn edge(&mut self, last: bool) {
        self.cursor = if last {
            self.line_count().saturating_sub(1)
        } else {
            0
        };
    }

    /// Puts the cursor on `line` (a click).
    pub fn move_to(&mut self, line: usize) {
        if line < self.line_count() {
            self.cursor = line;
        }
    }
}

/// Characters a line never shows as they are: controls and the marks that
/// reorder or hide text (a line could read otherwise than it runs).
pub fn is_hidden_char(ch: char) -> bool {
    (ch.is_control() && ch != '\t')
        || matches!(
            ch,
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
        )
}

/// A line with every hidden character shown as `⟨U+XXXX⟩`; `None` when it
/// has none (it is then drawn as is, with its colours).
pub fn visible_line(line: &str) -> Option<String> {
    if !line.chars().any(is_hidden_char) {
        return None;
    }
    let mut out = String::with_capacity(line.len() + 16);
    for ch in line.chars() {
        if is_hidden_char(ch) {
            out.push_str(&format!("⟨U+{:04X}⟩", u32::from(ch)));
        } else {
            out.push(ch);
        }
    }
    Some(out)
}
