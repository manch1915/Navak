//! `cmd.exe` command lines.

use super::{RawCommand, WordBuf, finish_cmd, finish_word, names_network_path};
use crate::ParseError;

/// Splits a `cmd.exe` command line into simple commands.
///
/// Quotes are removed the way the C runtime of the started program would remove them;
/// `%NAME%` and `!NAME!` are expansions and make the word dynamic.
pub(crate) fn parse(src: &str, _depth: usize) -> Result<Vec<RawCommand>, ParseError> {
    let s: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut cmd = RawCommand::default();
    let mut w = WordBuf::default();
    let mut groups = 0usize;
    let mut in_quote = false;
    let mut i = 0usize;
    while let Some(&c) = s.get(i) {
        if in_quote {
            match c {
                '"' => in_quote = false,
                '\n' => return Err(ParseError::UnclosedQuote),
                '%' => i = percent(&s, i, &mut w, &mut cmd),
                '!' => w.push_mark(),
                _ => w.push_quoted(c),
            }
            i += 1;
            continue;
        }
        match c {
            ' ' | '\t' | '\r' => finish_word(&mut cmd, &mut w),
            '\n' => {
                finish_word(&mut cmd, &mut w);
                finish_cmd(&mut out, &mut cmd);
            }
            '"' => {
                in_quote = true;
                w.mark_quoted();
            }
            '^' => match s.get(i + 1) {
                Some('\n') => i += 1,
                Some(&n) => {
                    w.push_quoted(n);
                    i += 1;
                }
                None => {}
            },
            '&' | '|' => {
                finish_word(&mut cmd, &mut w);
                finish_cmd(&mut out, &mut cmd);
                if s.get(i + 1) == Some(&c) {
                    i += 1;
                }
            }
            '(' if !w.started() && cmd.words.is_empty() => groups += 1,
            ')' if groups > 0 => {
                finish_word(&mut cmd, &mut w);
                finish_cmd(&mut out, &mut cmd);
                groups -= 1;
            }
            '<' | '>' => {
                if w.is_fd_number() {
                    let _fd = w.take();
                } else {
                    finish_word(&mut cmd, &mut w);
                }
                if matches!(s.get(i + 1), Some('>' | '&')) {
                    i += 1;
                }
                // The target is one word; it is not part of the arguments.
                i += 1;
                while matches!(s.get(i), Some(' ' | '\t')) {
                    i += 1;
                }
                let mut target = WordBuf::default();
                while let Some(&t) = s.get(i) {
                    if matches!(t, ' ' | '\t' | '\r' | '\n' | '&' | '|' | '<' | '>') {
                        break;
                    }
                    if t == '"' {
                        in_quote = !in_quote;
                    } else {
                        target.push(t);
                    }
                    i += 1;
                }
                if in_quote {
                    return Err(ParseError::UnclosedQuote);
                }
                match target.take() {
                    Some(t) if names_network_path(&t.text) => cmd.net_redirect = true,
                    // `%T%` and `!T!` are only known at run time and may name a network
                    // path; `%T%` may also add an operator before the line is split.
                    Some(t) if t.text.contains(['%', '!']) => {
                        cmd.dynamic_redirect = true;
                        cmd.expands_before_split |= t.text.contains('%');
                    }
                    _ => {}
                }
                continue;
            }
            '%' => i = percent(&s, i, &mut w, &mut cmd),
            '!' => w.push_mark(),
            '@' if !w.started() && cmd.words.is_empty() => {}
            '*' | '?' => w.push_glob(c),
            _ => w.push(c),
        }
        i += 1;
    }
    if in_quote {
        return Err(ParseError::UnclosedQuote);
    }
    finish_word(&mut cmd, &mut w);
    finish_cmd(&mut out, &mut cmd);
    // cmd takes everything between two percent signs as a variable name, spaces and
    // quotes included (`%a b%`), so any two on one line may be an expansion the word
    // reader above did not see.
    if !out.iter().any(|c| c.expands_before_split)
        && src
            .split('\n')
            .any(|line| line.matches('%').nth(1).is_some())
    {
        out.push(RawCommand {
            expands_before_split: true,
            ..RawCommand::default()
        });
    }
    Ok(out)
}

/// Reads `%NAME%`, `%%` or a lone `%` at `i`; returns the index of the last character read.
///
/// cmd expands `%NAME%` and the batch parameters before it splits the line into commands,
/// so their value may add `&`, `|` or a redirection: the command is marked for that.
fn percent(s: &[char], i: usize, w: &mut WordBuf, cmd: &mut RawCommand) -> usize {
    if s.get(i + 1) == Some(&'%') {
        // `%%i` is a loop variable inside `for`; under `call` the line is expanded a
        // second time and `%%X%%` becomes `%X%`.
        w.push_mark();
        cmd.expands_before_split = true;
        return i + 1;
    }
    let mut j = i + 1;
    while let Some(&c) = s.get(j) {
        if c == '%' {
            if j > i + 1 {
                w.push_mark();
                cmd.expands_before_split = true;
                return j;
            }
            break;
        }
        if matches!(c, '\n' | '"' | ' ') {
            break;
        }
        j += 1;
    }
    // `%~1` and similar batch parameters have no closing `%`.
    if matches!(s.get(i + 1), Some('~' | '0'..='9' | '*')) {
        w.push_mark();
        cmd.expands_before_split = true;
    } else {
        w.push('%');
    }
    i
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
    fn splits_and_unquotes() {
        assert_eq!(
            words(r#"@"git" pu^sh && (echo a) > nul"#),
            vec![vec!["git", "push"], vec!["echo", "a"]]
        );
    }

    #[test]
    fn percent_variables_are_dynamic() {
        let cmds = parse("%GIT% push", 0).unwrap_or_default();
        assert!(cmds[0].words[0].dynamic);
        let cmds = parse("echo 100%", 0).unwrap_or_default();
        assert!(!cmds[0].words[1].dynamic);
    }

    #[test]
    fn unclosed_quote_is_an_error() {
        assert_eq!(parse("git \"push", 0), Err(ParseError::UnclosedQuote));
    }
}
