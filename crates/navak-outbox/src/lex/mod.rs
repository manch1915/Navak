//! Splitting a command line into simple commands and words, one module per shell.
//!
//! The lexers do not run anything and do not expand anything. A piece whose value is only
//! known when the shell runs (a variable, a command substitution, a glob) is kept as
//! [`MARK`] inside the word text and the word is marked dynamic. Commands inside
//! substitutions, subshells and script blocks are returned as commands of their own,
//! because the shell runs them too.

pub(crate) mod cmd;
pub(crate) mod posix;
pub(crate) mod powershell;

use crate::ParseError;

/// Stands for a piece of a word that is only known when the shell runs.
pub(crate) const MARK: char = '\u{FFFC}';

/// Deepest nesting of substitutions, subshells and wrapped shells that is still read.
pub(crate) const MAX_DEPTH: usize = 12;

/// One word after quote removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Word {
    pub(crate) text: String,
    pub(crate) dynamic: bool,
    /// Part of the word was quoted or escaped: such a word is never a reserved word.
    pub(crate) quoted: bool,
}

impl Word {
    pub(crate) fn literal(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            dynamic: text.contains(MARK),
            quoted: false,
        }
    }

    pub(crate) fn placeholder() -> Self {
        Self {
            text: MARK.to_string(),
            dynamic: true,
            quoted: false,
        }
    }

    /// Whether the shell could turn this word into an option (a word that starts with `-`).
    pub(crate) fn could_be_option(&self) -> bool {
        if !self.dynamic {
            return false;
        }
        matches!(self.text.chars().next(), Some(MARK | '-' | '+' | '/'))
            || self.text.starts_with(['*', '?', '['])
    }
}

/// One simple command: the words in order and what the lexer noticed about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RawCommand {
    pub(crate) words: Vec<Word>,
    /// A redirection to `/dev/tcp/...` or `/dev/udp/...`: bash opens a network connection.
    pub(crate) net_redirect: bool,
    /// Environment variables the command sets for the rest of the line
    /// (PowerShell `$env:NAME = ...`).
    pub(crate) sets_env: Vec<String>,
    /// A redirection whose target is only known at run time: it may name a network device
    /// or a network path just as well as a local file.
    pub(crate) dynamic_redirect: bool,
    /// The shell expands part of the line before it splits it into commands (cmd
    /// `%NAME%`), so the value may add `&`, `|` or a redirection the text does not show.
    pub(crate) expands_before_split: bool,
    /// Part of the line next to this command could not be read (a here-document the
    /// shells may end in different places); the commands around it still were.
    pub(crate) unreadable: bool,
}

/// A word being built character by character.
#[derive(Debug, Default)]
pub(crate) struct WordBuf {
    text: String,
    started: bool,
    quoted: bool,
    dynamic: bool,
    glob: bool,
}

impl WordBuf {
    pub(crate) fn push(&mut self, c: char) {
        self.started = true;
        if c == MARK {
            self.dynamic = true;
        }
        self.text.push(c);
    }

    pub(crate) fn push_quoted(&mut self, c: char) {
        self.quoted = true;
        self.push(c);
    }

    pub(crate) fn mark_quoted(&mut self) {
        self.started = true;
        self.quoted = true;
    }

    pub(crate) fn push_mark(&mut self) {
        self.push(MARK);
    }

    pub(crate) fn push_glob(&mut self, c: char) {
        self.glob = true;
        self.push(c);
    }

    pub(crate) fn started(&self) -> bool {
        self.started
    }

    pub(crate) fn quoted(&self) -> bool {
        self.quoted
    }

    /// An unquoted run of digits right before `<` or `>` is a file descriptor, not a word.
    pub(crate) fn is_fd_number(&self) -> bool {
        !self.quoted && !self.text.is_empty() && self.text.chars().all(|c| c.is_ascii_digit())
    }

    pub(crate) fn is_star(&self) -> bool {
        !self.quoted && self.text == "*"
    }

    pub(crate) fn take(&mut self) -> Option<Word> {
        if !self.started {
            return None;
        }
        let buf = std::mem::take(self);
        let text = buf.text;
        // `[` and `[[` alone are the test command, not a pattern.
        let glob = buf.glob && text != "[" && text != "[[";
        // Brace expansion: `git{,}` or `{a..b}` turn one word into several.
        let brace =
            !buf.quoted && text.contains('{') && (text.contains(',') || text.contains(".."));
        Some(Word {
            dynamic: buf.dynamic || glob || brace,
            text,
            quoted: buf.quoted,
        })
    }
}

/// Moves a finished word into the command.
pub(crate) fn finish_word(cmd: &mut RawCommand, w: &mut WordBuf) {
    if let Some(word) = w.take() {
        cmd.words.push(word);
    }
}

/// Moves a finished command into the output.
pub(crate) fn finish_cmd(out: &mut Vec<RawCommand>, cmd: &mut RawCommand) {
    let done = std::mem::take(cmd);
    if !done.words.is_empty()
        || done.net_redirect
        || done.dynamic_redirect
        || done.expands_before_split
        || done.unreadable
        || !done.sets_env.is_empty()
    {
        out.push(done);
    }
}

/// Whether a word names a file on another machine: `\\host\share`, `//host/share`,
/// `\\host@SSL\DavWWWRoot`, `\\?\UNC\host\share`, also behind `--opt=`, a PowerShell
/// `-Name:` or a provider prefix `FileSystem::`. Windows opens such a path over SMB or
/// WebDAV, which sends the data written there, and the user's NTLM hash on any access.
pub(crate) fn names_network_path(text: &str) -> bool {
    let mut starts = vec![0usize];
    // Whether a `:` or `=` came before: kept as one flag so that a long word is read once.
    let mut separated = false;
    for (i, c) in text.char_indices() {
        if c == '=' {
            starts.push(i + 1);
        } else if c == ':' {
            let param = i > 0 && text.starts_with('-') && !separated;
            let provider = text[i + 1..].starts_with(':');
            let file_url = text[..i].eq_ignore_ascii_case("file");
            if param || file_url {
                starts.push(i + 1);
            }
            if provider {
                starts.push(i + 2);
            }
        }
        separated |= c == ':' || c == '=';
    }
    starts
        .into_iter()
        .any(|at| text.get(at..).is_some_and(is_network_path))
}

fn is_network_path(path: &str) -> bool {
    let sep = |c: char| c == '\\' || c == '/';
    let mut chars = path.chars();
    if !(chars.next().is_some_and(sep) && chars.next().is_some_and(sep)) {
        return false;
    }
    let rest = &path[2..];
    // `\\?\` and `\\.\` name a local file or device, unless the next part is `UNC`.
    if let Some(local) = rest
        .strip_prefix('?')
        .or_else(|| rest.strip_prefix('.'))
        .filter(|r| r.starts_with(sep))
    {
        let unc = local[1..]
            .get(..3)
            .is_some_and(|p| p.eq_ignore_ascii_case("unc"));
        return unc && local[4..].starts_with(sep);
    }
    // A host followed by a separator; `//c` alone is an MSYS way to write `/c`.
    match rest.find(sep) {
        Some(end) => end > 0,
        None => false,
    }
}

/// Checks the nesting depth before going one level deeper.
pub(crate) fn deeper(depth: usize) -> Result<usize, ParseError> {
    if depth >= MAX_DEPTH {
        Err(ParseError::TooDeep)
    } else {
        Ok(depth + 1)
    }
}
