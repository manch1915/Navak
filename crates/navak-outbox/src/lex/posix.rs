//! `bash` and `sh` command lines.

use super::{RawCommand, Word, WordBuf, deeper, finish_cmd, finish_word, names_network_path};
use crate::ParseError;

/// Splits a `bash`/`sh` command line into simple commands.
pub(crate) fn parse(src: &str, depth: usize) -> Result<Vec<RawCommand>, ParseError> {
    let chars: Vec<char> = src.chars().collect();
    let mut lexer = Posix {
        s: &chars,
        i: 0,
        depth,
        out: Vec::new(),
    };
    lexer.seq(None)?;
    Ok(lexer.out)
}

struct Heredoc {
    delim: String,
    quoted: bool,
    strip_tabs: bool,
}

/// Whether a line of an unquoted here-document ends in an unescaped backslash, which joins
/// the next line to it.
fn continues(line: &str) -> bool {
    line.chars().rev().take_while(|&c| c == '\\').count() % 2 == 1
}

/// A redirection target that opens a network connection: a bash network device or a path
/// on another machine.
fn opens_network(target: &str) -> bool {
    target.starts_with("/dev/tcp/") || target.starts_with("/dev/udp/") || names_network_path(target)
}

struct Posix<'a> {
    s: &'a [char],
    i: usize,
    depth: usize,
    out: Vec<RawCommand>,
}

fn is_delimiter(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\r' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>'
    )
}

impl Posix<'_> {
    fn peek(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }

    /// Reads commands until the end of input or until `end` closes the current group.
    fn seq(&mut self, end: Option<char>) -> Result<(), ParseError> {
        let mut cmd = RawCommand::default();
        let mut w = WordBuf::default();
        let mut heredocs: Vec<Heredoc> = Vec::new();
        loop {
            let Some(c) = self.peek(0) else {
                if end.is_some() {
                    return Err(ParseError::UnclosedSubstitution);
                }
                finish_word(&mut cmd, &mut w);
                finish_cmd(&mut self.out, &mut cmd);
                return Ok(());
            };
            match c {
                ' ' | '\t' => {
                    finish_word(&mut cmd, &mut w);
                    self.i += 1;
                }
                // The end of a Windows line.
                '\r' if self.peek(1) == Some('\n') => {
                    finish_word(&mut cmd, &mut w);
                    self.i += 1;
                }
                // bash reads a lone carriage return as part of a word, Git Bash as a blank;
                // the two disagree on what follows, e.g. whether `\r#` starts a comment.
                '\r' => return Err(ParseError::Unsupported),
                '\n' => {
                    finish_word(&mut cmd, &mut w);
                    finish_cmd(&mut self.out, &mut cmd);
                    self.i += 1;
                    self.read_heredocs(&mut heredocs)?;
                }
                '#' if !w.started() => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.i += 1;
                    }
                }
                ';' => {
                    finish_word(&mut cmd, &mut w);
                    finish_cmd(&mut self.out, &mut cmd);
                    self.i += 1;
                    // `;;` and `;&` only appear inside `case`, which is not read.
                    if matches!(self.peek(0), Some(';' | '&')) {
                        return Err(ParseError::Unsupported);
                    }
                }
                '&' if self.peek(1) == Some('>') => {
                    self.redirect(&mut cmd, &mut w, &mut heredocs)?;
                }
                '&' | '|' => {
                    finish_word(&mut cmd, &mut w);
                    finish_cmd(&mut self.out, &mut cmd);
                    self.i += 1;
                    if matches!(self.peek(0), Some('&' | '|')) {
                        self.i += 1;
                    }
                }
                '(' => {
                    // `((` is arithmetic in bash: its text is not commands, and `<<` there is a
                    // shift, not a here-document.
                    if self.peek(1) == Some('(') {
                        return Err(ParseError::Unsupported);
                    }
                    if w.started() || !cmd.words.is_empty() {
                        // `name()` is a function definition, `a (b)` a syntax error.
                        return Err(ParseError::Unsupported);
                    }
                    self.i += 1;
                    self.group(')')?;
                }
                ')' => {
                    if end != Some(')') {
                        return Err(ParseError::Unbalanced);
                    }
                    finish_word(&mut cmd, &mut w);
                    finish_cmd(&mut self.out, &mut cmd);
                    self.i += 1;
                    return Ok(());
                }
                '<' | '>' => self.redirect(&mut cmd, &mut w, &mut heredocs)?,
                _ => self.word_char(&mut w)?,
            }
        }
    }

    fn group(&mut self, end: char) -> Result<(), ParseError> {
        let saved = self.depth;
        self.depth = deeper(self.depth)?;
        let result = self.seq(Some(end));
        self.depth = saved;
        result
    }

    fn redirect(
        &mut self,
        cmd: &mut RawCommand,
        w: &mut WordBuf,
        heredocs: &mut Vec<Heredoc>,
    ) -> Result<(), ParseError> {
        if w.started() {
            if w.is_fd_number() {
                let _fd = w.take();
            } else {
                finish_word(cmd, w);
            }
        }
        match self.peek(0) {
            Some('&') => {
                // `&>` and `&>>`
                self.i += 2;
                if self.peek(0) == Some('>') {
                    self.i += 1;
                }
            }
            Some('<') => {
                self.i += 1;
                match self.peek(0) {
                    Some('<') => {
                        self.i += 1;
                        if self.peek(0) == Some('<') {
                            // Here-string: the next word is data, not a file.
                            self.i += 1;
                            let (data, _) = self.target_word()?;
                            cmd.net_redirect |= opens_network(&data.text);
                            return Ok(());
                        } else {
                            let strip_tabs = self.peek(0) == Some('-');
                            if strip_tabs {
                                self.i += 1;
                            }
                            let (delim, quoted) = self.target_word()?;
                            heredocs.push(Heredoc {
                                delim: delim.text,
                                quoted,
                                strip_tabs,
                            });
                            return Ok(());
                        }
                    }
                    Some('(') => {
                        self.i += 1;
                        self.group(')')?;
                        cmd.words.push(Word::placeholder());
                        return Ok(());
                    }
                    Some('&' | '>') => self.i += 1,
                    _ => {}
                }
            }
            _ => {
                self.i += 1;
                match self.peek(0) {
                    Some('>' | '|' | '&') => self.i += 1,
                    Some('(') => {
                        self.i += 1;
                        self.group(')')?;
                        cmd.words.push(Word::placeholder());
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
        let (target, _) = self.target_word()?;
        if opens_network(&target.text) {
            cmd.net_redirect = true;
        } else if target.dynamic {
            // `> "$T"` may be `/dev/tcp/...` or `//host/share` once the shell expands it.
            cmd.dynamic_redirect = true;
        }
        Ok(())
    }

    /// Reads the word after a redirection operator.
    fn target_word(&mut self) -> Result<(Word, bool), ParseError> {
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.i += 1;
        }
        let mut w = WordBuf::default();
        while let Some(c) = self.peek(0) {
            if is_delimiter(c) {
                break;
            }
            self.word_char(&mut w)?;
        }
        let quoted = w.quoted();
        match w.take() {
            Some(word) => Ok((word, quoted)),
            None => Err(ParseError::Unsupported),
        }
    }

    /// Reads the bodies of the here-documents opened on the line just ended. A body that
    /// cannot be read leaves an unreadable command of its own, and the commands around it
    /// are still read.
    fn read_heredocs(&mut self, pending: &mut Vec<Heredoc>) -> Result<(), ParseError> {
        for doc in pending.drain(..) {
            let mut unreadable = false;
            // bash ends a here-document at the end of input.
            while self.i < self.s.len() {
                let line = self.heredoc_line(&doc, &mut unreadable);
                let cmp = if doc.strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    line.as_str()
                };
                if cmp == doc.delim {
                    break;
                }
                if !doc.quoted && (line.contains("$(") || line.contains('`')) {
                    // The body would run commands while the here-document is read.
                    unreadable = true;
                }
            }
            if unreadable {
                self.out.push(RawCommand {
                    unreadable: true,
                    ..RawCommand::default()
                });
            }
        }
        Ok(())
    }

    /// One line of a here-document body. In an unquoted one bash joins a line that ends in
    /// a backslash to the next before it looks for the delimiter or a substitution; where
    /// that join decides whether the body ends, the line is marked unreadable, since a
    /// reader going line by line would end it elsewhere.
    fn heredoc_line(&mut self, doc: &Heredoc, unreadable: &mut bool) -> String {
        let strip = |line: &str| -> String {
            if doc.strip_tabs {
                line.trim_start_matches('\t').to_owned()
            } else {
                line.to_owned()
            }
        };
        let mut joined = String::new();
        let mut was_joined = false;
        let mut piece_is_delim = false;
        loop {
            let start = self.i;
            while self.peek(0).is_some_and(|c| c != '\n') {
                self.i += 1;
            }
            let raw: String = self.s[start..self.i].iter().collect();
            if self.i < self.s.len() {
                self.i += 1;
            }
            let line = raw.trim_end_matches('\r');
            piece_is_delim |= was_joined && strip(line) == doc.delim;
            if doc.quoted || !continues(line) {
                joined.push_str(line);
                break;
            }
            if line.len() < raw.len() {
                // A backslash before a carriage return: bash keeps both, Git Bash may not.
                *unreadable = true;
                joined.push_str(line);
                break;
            }
            piece_is_delim |= strip(line) == doc.delim;
            joined.push_str(&line[..line.len() - 1]);
            was_joined = true;
            if self.i >= self.s.len() {
                break;
            }
        }
        if was_joined && (piece_is_delim || strip(&joined) == doc.delim) {
            *unreadable = true;
        }
        joined
    }

    fn word_char(&mut self, w: &mut WordBuf) -> Result<(), ParseError> {
        let Some(c) = self.peek(0) else {
            return Ok(());
        };
        match c {
            '\\' => match self.peek(1) {
                Some('\n') => self.i += 2,
                // An escaped carriage return: a character to bash, a line break to Git Bash.
                Some('\r') => return Err(ParseError::Unsupported),
                Some(n) => {
                    w.push_quoted(n);
                    self.i += 2;
                }
                None => {
                    w.push('\\');
                    self.i += 1;
                }
            },
            '\'' => {
                self.i += 1;
                w.mark_quoted();
                loop {
                    match self.peek(0) {
                        None => return Err(ParseError::UnclosedQuote),
                        Some('\'') => {
                            self.i += 1;
                            break;
                        }
                        Some(ch) => {
                            w.push_quoted(ch);
                            self.i += 1;
                        }
                    }
                }
            }
            '"' => {
                self.i += 1;
                self.double_quoted(w)?;
            }
            '$' => self.dollar(w, false)?,
            '`' => self.backtick(w)?,
            '*' | '?' | '[' => {
                w.push_glob(c);
                self.i += 1;
            }
            _ => {
                w.push(c);
                self.i += 1;
            }
        }
        Ok(())
    }

    fn double_quoted(&mut self, w: &mut WordBuf) -> Result<(), ParseError> {
        w.mark_quoted();
        loop {
            match self.peek(0) {
                None => return Err(ParseError::UnclosedQuote),
                Some('"') => {
                    self.i += 1;
                    return Ok(());
                }
                Some('\\') => match self.peek(1) {
                    Some(n @ ('$' | '`' | '"' | '\\')) => {
                        w.push_quoted(n);
                        self.i += 2;
                    }
                    Some('\n') => self.i += 2,
                    Some(_) => {
                        w.push_quoted('\\');
                        self.i += 1;
                    }
                    None => return Err(ParseError::UnclosedQuote),
                },
                Some('$') => self.dollar(w, true)?,
                Some('`') => self.backtick(w)?,
                Some(ch) => {
                    w.push_quoted(ch);
                    self.i += 1;
                }
            }
        }
    }

    fn dollar(&mut self, w: &mut WordBuf, in_dq: bool) -> Result<(), ParseError> {
        match self.peek(1) {
            Some('(') if self.peek(2) == Some('(') => {
                // Arithmetic: `$(( ... ))`.
                self.i += 3;
                let mut level = 2usize;
                while level > 0 {
                    match self.peek(0) {
                        None => return Err(ParseError::UnclosedSubstitution),
                        Some('(') => level += 1,
                        Some(')') => level -= 1,
                        Some('`') => return Err(ParseError::Unsupported),
                        Some('$') if self.peek(1) == Some('(') => {
                            return Err(ParseError::Unsupported);
                        }
                        Some(_) => {}
                    }
                    self.i += 1;
                }
                w.push_mark();
            }
            Some('(') => {
                self.i += 2;
                self.group(')')?;
                w.push_mark();
            }
            Some('{') => {
                self.i += 2;
                let mut level = 1usize;
                while level > 0 {
                    match self.peek(0) {
                        None => return Err(ParseError::UnclosedSubstitution),
                        Some('{') => level += 1,
                        Some('}') => level -= 1,
                        Some('`') => return Err(ParseError::Unsupported),
                        Some('$') if self.peek(1) == Some('(') => {
                            return Err(ParseError::Unsupported);
                        }
                        Some(_) => {}
                    }
                    self.i += 1;
                }
                w.push_mark();
            }
            Some('\'') if !in_dq => {
                self.i += 2;
                w.mark_quoted();
                self.ansi_c(w)?;
            }
            Some('"') if !in_dq => {
                // `$"..."` is a translated string; the quote is read next.
                self.i += 1;
            }
            Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => {
                self.i += 1;
                while self
                    .peek(0)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    self.i += 1;
                }
                w.push_mark();
            }
            Some(ch) if ch.is_ascii_digit() || "@*#?$!-".contains(ch) => {
                self.i += 2;
                w.push_mark();
            }
            _ => {
                w.push_quoted('$');
                self.i += 1;
            }
        }
        Ok(())
    }

    /// `$'...'`: simple escapes are decoded, numeric ones make the word dynamic.
    fn ansi_c(&mut self, w: &mut WordBuf) -> Result<(), ParseError> {
        loop {
            match self.peek(0) {
                None => return Err(ParseError::UnclosedQuote),
                Some('\'') => {
                    self.i += 1;
                    return Ok(());
                }
                Some('\\') => {
                    let Some(n) = self.peek(1) else {
                        return Err(ParseError::UnclosedQuote);
                    };
                    self.i += 2;
                    match n {
                        'n' => w.push_quoted('\n'),
                        't' => w.push_quoted('\t'),
                        'r' => w.push_quoted('\r'),
                        '\\' | '\'' | '"' | '?' => w.push_quoted(n),
                        'a' | 'b' | 'e' | 'E' | 'f' | 'v' => w.push_quoted(' '),
                        _ => w.push_mark(),
                    }
                }
                Some(ch) => {
                    w.push_quoted(ch);
                    self.i += 1;
                }
            }
        }
    }

    fn backtick(&mut self, w: &mut WordBuf) -> Result<(), ParseError> {
        self.i += 1;
        let mut inner = String::new();
        loop {
            match self.peek(0) {
                None => return Err(ParseError::UnclosedSubstitution),
                Some('`') => {
                    self.i += 1;
                    break;
                }
                Some('\\') if matches!(self.peek(1), Some('`' | '\\' | '$')) => {
                    if let Some(n) = self.peek(1) {
                        inner.push(n);
                    }
                    self.i += 2;
                }
                Some(ch) => {
                    inner.push(ch);
                    self.i += 1;
                }
            }
        }
        let nested = parse(&inner, deeper(self.depth)?)?;
        self.out.extend(nested);
        w.push_mark();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(src: &str) -> Vec<Vec<String>> {
        match parse(src, 0) {
            Ok(cmds) => cmds
                .into_iter()
                .map(|c| c.words.into_iter().map(|w| w.text).collect())
                .collect(),
            Err(e) => panic!("parse failed: {e:?}"),
        }
    }

    #[test]
    fn splits_chains_and_removes_quotes() {
        assert_eq!(
            words(r#"git "push" && echo 'a b' ; g\it log | wc -l"#),
            vec![
                vec!["git", "push"],
                vec!["echo", "a b"],
                vec!["git", "log"],
                vec!["wc", "-l"],
            ]
        );
    }

    #[test]
    fn substitutions_become_commands_and_marks() {
        let cmds = parse("echo $(git push) `curl x`", 0).unwrap_or_default();
        let programs: Vec<&str> = cmds.iter().map(|c| c.words[0].text.as_str()).collect();
        assert_eq!(programs, vec!["git", "curl", "echo"]);
        assert!(cmds[2].words[1].dynamic);
    }

    #[test]
    fn heredoc_body_is_not_a_command() {
        assert_eq!(
            words("cat > f <<'EOF'\ngit push\nEOF\nls"),
            vec![vec!["cat"], vec!["ls"]]
        );
    }

    #[test]
    fn line_continuation_joins_words() {
        assert_eq!(words("git \\\npush"), vec![vec!["git", "push"]]);
    }

    #[test]
    fn broken_input_is_an_error() {
        assert_eq!(parse("git 'push", 0), Err(ParseError::UnclosedQuote));
        assert_eq!(
            parse("echo $(git push", 0),
            Err(ParseError::UnclosedSubstitution)
        );
        assert_eq!(parse("a )", 0), Err(ParseError::Unbalanced));
    }

    #[test]
    fn dev_tcp_redirect_is_noticed() {
        let cmds = parse("echo hi > /dev/tcp/example.com/80", 0).unwrap_or_default();
        assert!(cmds[0].net_redirect);
    }

    #[test]
    fn variables_leave_a_mark() {
        let cmds = parse("git${IFS}push", 0).unwrap_or_default();
        assert_eq!(
            cmds[0].words[0].text,
            format!("git{}push", super::super::MARK)
        );
        assert!(cmds[0].words[0].dynamic);
    }
}
