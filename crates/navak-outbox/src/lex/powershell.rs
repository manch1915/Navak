//! PowerShell command lines (Windows PowerShell 5.1 and PowerShell 7).

use super::{RawCommand, Word, WordBuf, deeper, finish_cmd, finish_word, names_network_path};
use crate::ParseError;

/// Splits a PowerShell command line into simple commands.
///
/// Script blocks `{ ... }`, groups `( ... )` and subexpressions `$( ... )` are read as
/// commands of their own, because they run; in the middle of a command they leave a dynamic
/// placeholder word.
pub(crate) fn parse(src: &str, depth: usize) -> Result<Vec<RawCommand>, ParseError> {
    let chars: Vec<char> = src.chars().collect();
    let mut lexer = Ps {
        s: &chars,
        i: 0,
        depth,
        out: Vec::new(),
    };
    lexer.seq(None)?;
    Ok(lexer.out)
}

struct Ps<'a> {
    s: &'a [char],
    i: usize,
    depth: usize,
    out: Vec<RawCommand>,
}

fn is_single_quote(c: char) -> bool {
    matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}')
}

fn is_double_quote(c: char) -> bool {
    matches!(c, '"' | '\u{201C}' | '\u{201D}' | '\u{201E}')
}

fn is_dash(c: char) -> bool {
    matches!(c, '-' | '\u{2013}' | '\u{2014}' | '\u{2015}')
}

fn is_delimiter(c: char) -> bool {
    matches!(
        c,
        '\r' | '\n' | ';' | '&' | '|' | '(' | ')' | '{' | '}' | '<' | '>'
    ) || is_blank(c)
        || is_odd_line_end(c)
}

/// A character PowerShell reads as a blank between words: the no-break space and the
/// other Unicode spaces count, not only the space and the tab.
fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\u{B}' | '\u{C}')
        || (!c.is_ascii() && c.is_whitespace() && !is_odd_line_end(c))
}

/// Line and paragraph separators whose meaning to PowerShell is not certain.
fn is_odd_line_end(c: char) -> bool {
    matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}')
}

impl Ps<'_> {
    fn peek(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }

    fn seq(&mut self, end: Option<char>) -> Result<(), ParseError> {
        let mut cmd = RawCommand::default();
        let mut w = WordBuf::default();
        loop {
            let Some(c) = self.peek(0) else {
                if end.is_some() {
                    return Err(ParseError::UnclosedSubstitution);
                }
                self.finish(&mut cmd, &mut w);
                finish_cmd(&mut self.out, &mut cmd);
                return Ok(());
            };
            match c {
                '\r' if self.peek(1) == Some('\n') => {
                    self.finish(&mut cmd, &mut w);
                    self.i += 1;
                }
                // PowerShell ends a statement at a lone carriage return too.
                '\r' => return Err(ParseError::Unsupported),
                c if is_odd_line_end(c) => return Err(ParseError::Unsupported),
                c if is_blank(c) => {
                    self.finish(&mut cmd, &mut w);
                    self.i += 1;
                }
                '\n' | ';' => {
                    self.finish(&mut cmd, &mut w);
                    finish_cmd(&mut self.out, &mut cmd);
                    self.i += 1;
                }
                '|' => {
                    self.finish(&mut cmd, &mut w);
                    finish_cmd(&mut self.out, &mut cmd);
                    self.i += 1;
                    if self.peek(0) == Some('|') {
                        self.i += 1;
                    }
                }
                '&' => {
                    self.finish(&mut cmd, &mut w);
                    if self.peek(1) == Some('&') {
                        finish_cmd(&mut self.out, &mut cmd);
                        self.i += 2;
                    } else if cmd.words.is_empty() {
                        // The call operator: `& git push`, `& "C:\...\git.exe" push`.
                        self.i += 1;
                    } else {
                        // A trailing `&` runs the pipeline as a background job.
                        finish_cmd(&mut self.out, &mut cmd);
                        self.i += 1;
                    }
                }
                '#' if !w.started() => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.i += 1;
                    }
                }
                '<' if self.peek(1) == Some('#') => {
                    self.i += 2;
                    loop {
                        match self.peek(0) {
                            None => return Err(ParseError::UnclosedQuote),
                            Some('#') if self.peek(1) == Some('>') => {
                                self.i += 2;
                                break;
                            }
                            Some(_) => self.i += 1,
                        }
                    }
                }
                // `<` is reserved for future use in PowerShell.
                '<' => return Err(ParseError::Unsupported),
                '>' => self.redirect(&mut cmd, &mut w)?,
                '(' | '{' => {
                    let at_start = cmd.words.is_empty() && !w.started();
                    self.finish(&mut cmd, &mut w);
                    self.i += 1;
                    self.group(if c == '(' { ')' } else { '}' })?;
                    if !at_start {
                        cmd.words.push(Word::placeholder());
                    }
                }
                ')' | '}' => {
                    if end != Some(c) {
                        return Err(ParseError::Unbalanced);
                    }
                    self.finish(&mut cmd, &mut w);
                    finish_cmd(&mut self.out, &mut cmd);
                    self.i += 1;
                    return Ok(());
                }
                '@' if matches!(self.peek(1), Some('(' | '{')) => {
                    // Array and hash table literals: the `(` or `{` is read next.
                    self.i += 1;
                }
                // Only at the start of a word: `a@'x'` is the word `a@x`.
                '@' if !w.started()
                    && self
                        .peek(1)
                        .is_some_and(|n| is_single_quote(n) || is_double_quote(n)) =>
                {
                    self.here_string(&mut w)?;
                }
                '@' if self
                    .peek(1)
                    .is_some_and(|n| n.is_ascii_alphanumeric() || n == '_') =>
                {
                    // Splatting: `@args` expands to any arguments.
                    self.i += 1;
                    while self
                        .peek(0)
                        .is_some_and(|n| n.is_ascii_alphanumeric() || n == '_')
                    {
                        self.i += 1;
                    }
                    w.push_mark();
                }
                '$' if !w.started() && cmd.words.is_empty() => {
                    if let Some(name) = self.env_assignment() {
                        cmd.sets_env.push(name);
                    }
                    self.word_char(&mut w)?;
                }
                '-' if !w.started()
                    && self.peek(1) == Some('-')
                    && self.peek(2) == Some('%')
                    && self.peek(3).is_none_or(char::is_whitespace) =>
                {
                    self.stop_parsing(&mut cmd);
                }
                _ => self.word_char(&mut w)?,
            }
        }
    }

    /// Ends a word; a word that starts with an en or em dash is a parameter, as with `-`.
    fn finish(&self, cmd: &mut RawCommand, w: &mut WordBuf) {
        finish_word(cmd, w);
        if let Some(last) = cmd.words.last_mut()
            && let Some(first) = last.text.chars().next()
            && first != '-'
            && is_dash(first)
        {
            last.text = format!("-{}", &last.text[first.len_utf8()..]);
        }
    }

    fn group(&mut self, end: char) -> Result<(), ParseError> {
        let saved = self.depth;
        self.depth = deeper(self.depth)?;
        let result = self.seq(Some(end));
        self.depth = saved;
        result
    }

    /// The variable name when the statement here is `$env:NAME = ...` or
    /// `${env:NAME} = ...` (any assignment operator); the cursor does not move.
    fn env_assignment(&self) -> Option<String> {
        let rest: String = self.s[self.i..].iter().take(512).collect();
        let lower = rest.to_lowercase();
        let (name, after) = if lower.starts_with("${env:") {
            let end = rest.find('}')?;
            (&rest[6..end], &rest[end + 1..])
        } else if lower.starts_with("$env:") {
            let body = &rest[5..];
            let end = body
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(body.len());
            (&body[..end], &body[end..])
        } else {
            return None;
        };
        let op = after.trim_start_matches(is_blank);
        let assigns = ["=", "+=", "-=", "*=", "/=", "%=", "??="]
            .iter()
            .any(|o| op.starts_with(o))
            && !op.starts_with("==");
        (assigns && !name.is_empty()).then(|| name.to_owned())
    }

    /// `--%`: the rest of the pipeline element goes to the program as it is. A line end or
    /// a `|` still ends it, and what follows is read as PowerShell again.
    fn stop_parsing(&mut self, cmd: &mut RawCommand) {
        self.i += 3;
        let start = self.i;
        while self.peek(0).is_some_and(|c| c != '\n' && c != '|') {
            self.i += 1;
        }
        let rest: String = self.s[start..self.i].iter().collect();
        for part in rest.split_whitespace() {
            let mut word = Word::literal(part.trim_matches('"'));
            // cmd-style `%NAME%` is still expanded after `--%`.
            if part.contains('%') {
                word.dynamic = true;
            }
            cmd.words.push(word);
        }
    }

    fn redirect(&mut self, cmd: &mut RawCommand, w: &mut WordBuf) -> Result<(), ParseError> {
        if w.started() {
            // `2>` names a stream and `*>` every stream; neither is a word.
            if w.is_fd_number() || w.is_star() {
                let _fd = w.take();
            } else {
                self.finish(cmd, w);
            }
        }
        self.i += 1;
        if self.peek(0) == Some('>') {
            self.i += 1;
        }
        if self.peek(0) == Some('&') {
            // `2>&1`: the target is a stream number.
            self.i += 1;
        }
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.i += 1;
        }
        let start = self.i;
        let mut target = WordBuf::default();
        while let Some(c) = self.peek(0) {
            if is_delimiter(c) {
                break;
            }
            self.word_char(&mut target)?;
        }
        let written: String = self.s[start..self.i].iter().collect();
        match target.take() {
            Some(t) if names_network_path(&t.text) => cmd.net_redirect = true,
            // `> $null` discards the output; any other variable may hold a network path.
            Some(t) if t.dynamic && !written.eq_ignore_ascii_case("$null") => {
                cmd.dynamic_redirect = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn here_string(&mut self, w: &mut WordBuf) -> Result<(), ParseError> {
        let Some(q) = self.peek(1) else {
            return Err(ParseError::UnclosedQuote);
        };
        let double = is_double_quote(q);
        self.i += 2;
        w.mark_quoted();
        // Once a subexpression could not be followed, the rest of the string is read as
        // text: trying again at every later `$` would read the same tail again each time.
        let mut gave_up = false;
        loop {
            match self.peek(0) {
                None => return Err(ParseError::UnclosedQuote),
                Some('\n')
                    if self.peek(1).is_some_and(|n| {
                        if double {
                            is_double_quote(n)
                        } else {
                            is_single_quote(n)
                        }
                    }) && self.peek(2) == Some('@') =>
                {
                    self.i += 3;
                    return Ok(());
                }
                // A backtick escapes the next character, as in `"..."`: `` `$( `` is text.
                Some('`') if double && self.peek(1).is_some_and(|n| n != '\n' && n != '\r') => {
                    if let Some(n) = self.peek(1) {
                        w.push_quoted(n);
                    }
                    self.i += 2;
                    continue;
                }
                Some('$') if double && gave_up => w.push_mark(),
                // Subexpressions run while the string is built, as in `"..."`.
                Some('$') if double => {
                    let (at, found) = (self.i, self.out.len());
                    if self.dollar(w).is_err() {
                        // The string ends where this reader cannot follow the subexpression:
                        // that piece is unreadable, the commands around it are still read.
                        self.i = at + 1;
                        self.out.truncate(found);
                        self.out.push(RawCommand {
                            unreadable: true,
                            ..RawCommand::default()
                        });
                        w.push_mark();
                        gave_up = true;
                    }
                    continue;
                }
                Some(c) => w.push_quoted(c),
            }
            self.i += 1;
        }
    }

    fn word_char(&mut self, w: &mut WordBuf) -> Result<(), ParseError> {
        let Some(c) = self.peek(0) else {
            return Ok(());
        };
        if c == '`' {
            match self.peek(1) {
                Some('\n') => self.i += 2,
                Some('\r') if self.peek(2) == Some('\n') => self.i += 3,
                Some('\r') => return Err(ParseError::Unsupported),
                Some(n) => {
                    w.push_quoted(n);
                    self.i += 2;
                }
                None => {
                    w.push('`');
                    self.i += 1;
                }
            }
        } else if is_single_quote(c) {
            self.i += 1;
            w.mark_quoted();
            loop {
                match self.peek(0) {
                    None => return Err(ParseError::UnclosedQuote),
                    Some(q) if is_single_quote(q) => {
                        if self.peek(1).is_some_and(is_single_quote) {
                            w.push_quoted(q);
                            self.i += 2;
                        } else {
                            self.i += 1;
                            break;
                        }
                    }
                    Some(ch) => {
                        w.push_quoted(ch);
                        self.i += 1;
                    }
                }
            }
        } else if is_double_quote(c) {
            self.i += 1;
            self.double_quoted(w)?;
        } else if c == '$' {
            self.dollar(w)?;
        } else if matches!(c, '*' | '?' | '[') {
            w.push_glob(c);
            self.i += 1;
        } else {
            w.push(c);
            self.i += 1;
        }
        Ok(())
    }

    fn double_quoted(&mut self, w: &mut WordBuf) -> Result<(), ParseError> {
        w.mark_quoted();
        loop {
            match self.peek(0) {
                None => return Err(ParseError::UnclosedQuote),
                Some('`') => match self.peek(1) {
                    Some(n) => {
                        w.push_quoted(match n {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            '0' => ' ',
                            other => other,
                        });
                        self.i += 2;
                    }
                    None => return Err(ParseError::UnclosedQuote),
                },
                Some(q) if is_double_quote(q) => {
                    if self.peek(1).is_some_and(is_double_quote) {
                        w.push_quoted(q);
                        self.i += 2;
                    } else {
                        self.i += 1;
                        return Ok(());
                    }
                }
                Some('$') => self.dollar(w)?,
                Some(ch) => {
                    w.push_quoted(ch);
                    self.i += 1;
                }
            }
        }
    }

    fn dollar(&mut self, w: &mut WordBuf) -> Result<(), ParseError> {
        match self.peek(1) {
            Some('(') => {
                self.i += 2;
                self.group(')')?;
                w.push_mark();
            }
            Some('{') => {
                self.i += 2;
                while self.peek(0).is_some_and(|c| c != '}') {
                    self.i += 1;
                }
                if self.peek(0).is_none() {
                    return Err(ParseError::UnclosedSubstitution);
                }
                self.i += 1;
                w.push_mark();
            }
            Some(n) if n.is_ascii_alphanumeric() || n == '_' => {
                self.i += 1;
                while self
                    .peek(0)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
                {
                    self.i += 1;
                }
                w.push_mark();
            }
            Some('$' | '?' | '^') => {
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
    fn call_operator_and_quotes() {
        assert_eq!(
            words(r#"& "C:\Program Files\Git\cmd\git.exe" push; g`it 'log'"#),
            vec![
                vec![r"C:\Program Files\Git\cmd\git.exe", "push"],
                vec!["git", "log"],
            ]
        );
    }

    #[test]
    fn script_blocks_are_read() {
        let programs: Vec<String> = words("Invoke-Command { git push } | Out-Null")
            .into_iter()
            .map(|c| c[0].clone())
            .collect();
        assert_eq!(programs, vec!["git", "Invoke-Command", "Out-Null"]);
    }

    #[test]
    fn smart_quotes_and_dashes() {
        assert_eq!(
            words("\u{2018}git\u{2019} push \u{2013}force"),
            vec![vec!["git", "push", "-force"]]
        );
    }

    #[test]
    fn variables_are_dynamic() {
        let cmds = parse("$g push", 0).unwrap_or_default();
        assert!(cmds[0].words[0].dynamic);
    }
}
