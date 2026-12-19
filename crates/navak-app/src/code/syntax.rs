//! Syntax highlighting of code, line by line and resumable, by role.
//!
//! The grammars are `syntect`'s built-in set (Sublime Text's packages) plus
//! two small ones written here for TOML and PowerShell, which that set
//! lacks. TypeScript goes through the JavaScript grammar: close enough for
//! reading, and the set's own TypeScript (in `two-face`) took 0.9 s for
//! 2,000 lines (`docs/DECISIONS.md`).
//!
//! A highlight is a list of roles per line, never colours: the view
//! resolves a role through the theme's tokens when it draws, so a change of
//! theme repaints without highlighting again. Highlighting stops after any
//! complete line and resumes from the state it left ([`Resume`]), so a block
//! that grows while it streams costs its new lines only.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use syntect::parsing::syntax_definition::{Context, MatchOperation, MatchPattern, Pattern};
use syntect::parsing::{
    ParseState, Scope, ScopeStack, SyntaxDefinition, SyntaxReference, SyntaxSet, SyntaxSetBuilder,
};

/// What a run of code is, as far as colour goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SyntaxRole {
    /// Keywords and storage words: `fn`, `if`, `let`.
    Keyword,
    /// Type and class names.
    Type,
    /// Function names, where they are declared or called.
    Function,
    /// String and character literals.
    String,
    /// Numbers and language constants: `42`, `true`, `None`.
    Number,
    /// Comments.
    Comment,
    /// An added line of a diff.
    Inserted,
    /// A removed line of a diff.
    Deleted,
}

/// A run of a line with a role: bytes `start..end` of the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// First byte, within the line.
    pub start: u32,
    /// Byte after the last.
    pub end: u32,
    /// What the run is.
    pub role: SyntaxRole,
}

/// A grammar ready to highlight with: the loaded sets, which of the two it
/// lives in and its index there. Holding one keeps the sets loaded.
#[derive(Clone)]
pub struct Grammar {
    sets: Arc<Sets>,
    extra: bool,
    index: usize,
}

impl Grammar {
    fn set(&self) -> &SyntaxSet {
        if self.extra {
            &self.sets.extra
        } else {
            &self.sets.builtin
        }
    }

    fn syntax(&self) -> &SyntaxReference {
        &self.set().syntaxes()[self.index]
    }

    /// The grammar's name, for tests and measurements.
    pub fn name(&self) -> &str {
        &self.syntax().name
    }
}

/// Where highlighting stopped: the parser's state after the last line done.
#[derive(Clone, Debug)]
pub struct Resume {
    parse: ParseState,
    stack: ScopeStack,
}

impl Resume {
    /// The state before the first line.
    pub fn start(grammar: &Grammar) -> Self {
        Self {
            parse: ParseState::new(grammar.syntax()),
            stack: ScopeStack::new(),
        }
    }
}

struct Sets {
    builtin: SyntaxSet,
    extra: SyntaxSet,
}

/// The loaded grammars. They keep every regex they compiled, which adds up
/// to tens of megabytes over a dozen languages, so they are let go when no
/// highlighting has run for a while ([`release`]) and loaded again on
/// demand: the parser states in flight stay valid, since a reload gives the
/// same contexts the same ids.
static SETS: Mutex<Option<Arc<Sets>>> = Mutex::new(None);

/// Grammars highlighted with since the sets were loaded, by name.
static USED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Languages whose compiled regexes may be resident at once. Each costs
/// about 4 MB (59 MB for the fourteen of the code feed, 106 MB when eight
/// threads highlight at once, each with its own regex caches); a third
/// language loads the sets afresh, so a feed of many languages keeps the
/// regexes of the last two, not all of them. Three kept the code feed's
/// peak at 151.7–153.2 MB against the 150 MB budget (10.12.2026); reloading
/// costs a few milliseconds off the interface thread.
pub const MAX_GRAMMARS: usize = 2;

/// The sets, made fresh first when `name` would be one language too many.
fn sets_for(name: &'static str) -> Arc<Sets> {
    let mut sets = SETS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut used = USED.lock().unwrap_or_else(PoisonError::into_inner);
    if !used.contains(&name) {
        if used.len() >= MAX_GRAMMARS {
            // Jobs running keep the old sets until they end.
            sets.take();
            used.clear();
        }
        used.push(name);
    }
    drop(used);
    sets.get_or_insert_with(|| {
        Arc::new(Sets {
            builtin: SyntaxSet::load_defaults_newlines(),
            extra: extra_set(),
        })
    })
    .clone()
}

/// Lets the grammars go; the next highlight loads them again. Jobs still
/// running keep theirs until they end.
pub fn release() {
    let mut sets = SETS.lock().unwrap_or_else(PoisonError::into_inner);
    sets.take();
    USED.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// Lets the grammars go if `idle` still says so with the grammars locked,
/// so a job loading them meanwhile is not raced.
pub fn release_if(idle: impl FnOnce() -> bool) {
    let mut sets = SETS.lock().unwrap_or_else(PoisonError::into_inner);
    if idle() {
        sets.take();
        USED.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

/// Whether the grammars are loaded, for tests and measurements.
pub fn loaded() -> bool {
    SETS.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
}

/// The grammar for a fence's language or a file extension; `None` for one
/// this build does not know, which is then shown without colours.
///
/// The first call loads the grammars (a few milliseconds and about a
/// megabyte); call it off the interface thread.
pub fn grammar_for(lang: &str) -> Option<Grammar> {
    let token = lang.trim().to_ascii_lowercase();
    // The fence's info string may carry more after the language.
    let token = token.split([' ', ',', '{']).next().unwrap_or_default();
    let token = token.rsplit('.').next().unwrap_or(token);
    let (set_name, name) = match token {
        "rust" | "rs" => (Set::Builtin, "Rust"),
        "ts" | "tsx" | "typescript" | "mts" | "cts" | "js" | "jsx" | "javascript" | "mjs"
        | "cjs" => (Set::Builtin, "JavaScript"),
        "py" | "python" | "pyi" => (Set::Builtin, "Python"),
        "json" | "jsonc" | "json5" => (Set::Builtin, "JSON"),
        "yaml" | "yml" => (Set::Builtin, "YAML"),
        "bash" | "sh" | "shell" | "zsh" | "console" | "shellsession" => (Set::Extra, "Shell"),
        "md" | "markdown" => (Set::Extra, "Markdown"),
        "diff" | "patch" => (Set::Builtin, "Diff"),
        "html" | "htm" | "xhtml" => (Set::Builtin, "HTML"),
        "css" => (Set::Builtin, "CSS"),
        "go" | "golang" => (Set::Builtin, "Go"),
        "sql" => (Set::Builtin, "SQL"),
        "c" | "h" => (Set::Builtin, "C"),
        "cpp" | "c++" | "cc" | "hpp" => (Set::Builtin, "C++"),
        "cs" | "csharp" => (Set::Builtin, "C#"),
        "java" => (Set::Builtin, "Java"),
        "xml" | "svg" | "csproj" => (Set::Builtin, "XML"),
        "toml" | "lock" => (Set::Extra, "TOML"),
        "ps1" | "psm1" | "psd1" | "powershell" | "pwsh" | "ps" => (Set::Extra, "PowerShell"),
        _ => return None,
    };
    let sets = sets_for(name);
    let extra = matches!(set_name, Set::Extra);
    let set = if extra { &sets.extra } else { &sets.builtin };
    let index = set
        .syntaxes()
        .iter()
        .position(|syntax| syntax.name == name)?;
    Some(Grammar { sets, extra, index })
}

enum Set {
    Builtin,
    Extra,
}

/// A line longer than this is left plain and never reaches a grammar: the
/// regexes run over the whole line at every token, so a minified file or a
/// data dump costs seconds of a background thread for colours no one reads.
pub const LINE_BYTES: usize = 4 << 10;

/// How much one call of [`highlight_lines`] may do.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    /// Lines at most.
    pub lines: usize,
    /// Bytes given to the grammar at most; the first line is done whatever
    /// its size.
    pub bytes: usize,
}

impl Budget {
    /// No limit but the lines: for tests.
    pub const fn lines(lines: usize) -> Self {
        Self {
            lines,
            bytes: usize::MAX,
        }
    }
}

/// Highlights the complete lines of `code` from byte `from` on, carrying
/// `resume` along; returns the spans of each line done and the byte after
/// the last line done.
///
/// A line is complete when a newline ends it; with `to_end` the last line
/// counts too (the block is finished). `budget` caps the lines and bytes
/// done in one call, so a huge block yields back now and then. A line over
/// [`LINE_BYTES`] gets no spans, and the parser state goes on as if it was
/// not there.
pub fn highlight_lines(
    grammar: &Grammar,
    resume: &mut Resume,
    code: &str,
    from: usize,
    to_end: bool,
    budget: Budget,
) -> (Vec<Box<[Span]>>, usize) {
    let mut lines = Vec::new();
    let mut at = from;
    let mut bytes = 0;
    while at < code.len()
        && lines.len() < budget.lines
        && (lines.is_empty() || bytes < budget.bytes)
    {
        let rest = &code[at..];
        let line_end = match rest.find('\n') {
            Some(newline) => at + newline + 1,
            None if to_end => code.len(),
            None => break,
        };
        let line = &code[at..line_end];
        if line.len() > LINE_BYTES {
            lines.push(Box::default());
        } else {
            bytes += line.len();
            lines.push(highlight_line(grammar, resume, line));
        }
        at = line_end;
    }
    (lines, at)
}

fn highlight_line(grammar: &Grammar, resume: &mut Resume, line: &str) -> Box<[Span]> {
    // The grammars expect each line to end with a newline.
    let owned;
    let input = if line.ends_with('\n') {
        line
    } else {
        owned = format!("{line}\n");
        &owned
    };
    let Ok(changes) = resume.parse.parse_line(input, grammar.set()) else {
        // A grammar that fails on a line leaves it plain; later lines
        // start from a fresh state so one bad line cannot colour the rest.
        resume.parse = ParseState::new(grammar.syntax());
        resume.stack = ScopeStack::new();
        return Box::default();
    };
    let visible = line.trim_end_matches(['\n', '\r']).len();
    let mut spans: Vec<Span> = Vec::new();
    let mut start = 0;
    let mut role = role_of(&resume.stack);
    let mut push = |from: usize, to: usize, role: Option<SyntaxRole>| {
        let (from, to) = (from.min(visible), to.min(visible));
        let Some(role) = role else { return };
        if from >= to {
            return;
        }
        let (from, to) = (from as u32, to as u32);
        match spans.last_mut() {
            Some(last) if last.end == from && last.role == role => last.end = to,
            _ => spans.push(Span {
                start: from,
                end: to,
                role,
            }),
        }
    };
    for (offset, op) in &changes {
        if *offset > start {
            push(start, *offset, role);
            start = *offset;
        }
        if resume.stack.apply(op).is_err() {
            resume.stack = ScopeStack::new();
        }
        role = role_of(&resume.stack);
    }
    push(start, visible, role);
    spans.into_boxed_slice()
}

/// Scope prefixes and the role they give, most specific first; `None`
/// keeps the run plain (operators and punctuation stay the text colour).
fn rules() -> &'static [(Scope, Option<SyntaxRole>)] {
    static RULES: OnceLock<Vec<(Scope, Option<SyntaxRole>)>> = OnceLock::new();
    RULES.get_or_init(|| {
        use SyntaxRole::*;
        [
            ("comment", Some(Comment)),
            ("punctuation.definition.comment", Some(Comment)),
            ("markup.inserted", Some(Inserted)),
            ("markup.deleted", Some(Deleted)),
            ("meta.diff.range", Some(Function)),
            ("meta.diff.header", Some(Type)),
            ("string", Some(String)),
            ("constant.character", Some(String)),
            ("markup.raw", Some(String)),
            ("constant.numeric", Some(Number)),
            ("constant.language", Some(Number)),
            ("constant.other", Some(Number)),
            ("support.constant", Some(Number)),
            ("entity.name.function", Some(Function)),
            ("support.function", Some(Function)),
            ("variable.function", Some(Function)),
            ("entity.name.type", Some(Type)),
            ("entity.name.class", Some(Type)),
            ("entity.name.struct", Some(Type)),
            ("entity.name.enum", Some(Type)),
            ("entity.name.trait", Some(Type)),
            ("entity.name.tag", Some(Type)),
            ("entity.name.section", Some(Keyword)),
            ("entity.other.inherited-class", Some(Type)),
            ("support.type", Some(Type)),
            ("support.class", Some(Type)),
            ("markup.heading", Some(Keyword)),
            ("markup.quote", Some(Comment)),
            ("keyword.operator", None),
            ("punctuation", None),
            ("keyword", Some(Keyword)),
            ("storage", Some(Keyword)),
            ("variable.language", Some(Keyword)),
            ("variable.parameter", None),
        ]
        .into_iter()
        .filter_map(|(prefix, role)| Scope::new(prefix).ok().map(|scope| (scope, role)))
        .collect()
    })
}

fn role_of(stack: &ScopeStack) -> Option<SyntaxRole> {
    let rules = rules();
    for scope in stack.as_slice().iter().rev() {
        if let Some((_, role)) = rules.iter().find(|(prefix, _)| prefix.is_prefix_of(*scope)) {
            return *role;
        }
    }
    None
}

/// TOML and PowerShell, which the built-in set lacks, and light Shell and
/// Markdown: one context each, a rule per kind of token. Enough to read
/// code by; a line at a time, so a multi-line string is coloured on its
/// first line only.
fn extra_set() -> SyntaxSet {
    let mut builder = SyntaxSetBuilder::new();
    builder.add(simple_syntax(
        "TOML",
        &["toml"],
        "source.toml",
        &[
            // `$` would not match before the line's newline here.
            (r"#[^\n]*", "comment.line.toml"),
            (r#""""|'''"#, "string.quoted.triple.toml"),
            (r#""(?:[^"\\]|\\.)*"?"#, "string.quoted.double.toml"),
            (r"'[^']*'?", "string.quoted.single.toml"),
            (r"^\s*\[\[?[^\]]*\]\]?", "entity.name.section.toml"),
            (r"\b(?:true|false|inf|nan)\b", "constant.language.toml"),
            (
                r"[+-]?\b(?:0x[0-9A-Fa-f_]+|0o[0-7_]+|0b[01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?)\b(?:[-:T.\dZ+]*)",
                "constant.numeric.toml",
            ),
            (r"^\s*[A-Za-z0-9_.\-]+(?=\s*=)", "entity.name.type.key.toml"),
        ],
    ));
    builder.add(simple_syntax(
        "PowerShell",
        &["ps1", "psm1", "psd1"],
        "source.powershell",
        &[
            (r"<#.*?(?:#>|(?=\n))", "comment.block.powershell"),
            (r"#[^\n]*", "comment.line.powershell"),
            (r#""(?:[^"`]|`.)*"?"#, "string.quoted.double.powershell"),
            (r"'[^']*'?", "string.quoted.single.powershell"),
            (
                r"(?i)\b(?:begin|break|catch|class|continue|data|do|dynamicparam|else|elseif|end|enum|exit|filter|finally|for|foreach|function|if|in|param|process|return|switch|throw|trap|try|until|using|while)\b",
                "keyword.control.powershell",
            ),
            (r"(?i)\$(?:true|false|null)\b", "constant.language.powershell"),
            (r"\$\{[^}]*\}|\$[A-Za-z_][\w:]*", "variable.other.powershell"),
            (
                r"\b[A-Z][a-z]+-[A-Z][A-Za-z]+\b",
                "support.function.cmdlet.powershell",
            ),
            (
                r"(?i)(?<![\w$])-(?:eq|ne|gt|ge|lt|le|like|notlike|match|notmatch|and|or|not|contains|in|is)\b",
                "keyword.operator.powershell",
            ),
            (r"(?<![\w$])-[A-Za-z][\w]*", "variable.parameter.powershell"),
            (r"\[[A-Za-z_][\w.\[\]]*\]", "support.type.powershell"),
            (r"\b\d+(?:\.\d+)?(?:[kmgtp]b)?\b", "constant.numeric.powershell"),
        ],
    ));
    // The built-in shell grammar compiles about 15 MB of regexes, and
    // shell commands come in every session.
    builder.add(simple_syntax(
        "Shell",
        &["sh", "bash", "zsh"],
        "source.shell",
        &[
            (r"(?<![\w$#])#[^\n]*", "comment.line.shell"),
            (r#""(?:[^"\\]|\\.)*"?"#, "string.quoted.double.shell"),
            (r"'[^']*'?", "string.quoted.single.shell"),
            (
                r"(?<![-\w./$])(?:if|then|else|elif|fi|for|while|until|do|done|case|esac|in|function|select|return|exit|break|continue|local|export|readonly|declare)(?![-\w./])",
                "keyword.control.shell",
            ),
            (
                r"(?<![-\w./$])(?:echo|printf|cd|pwd|read|source|eval|exec|set|unset|shift|test|trap|wait|alias|cat|grep|sed|awk|ls|rm|cp|mv|mkdir|touch|find|xargs|sort|head|tail|wc|chmod|git|cargo|npm|npx|curl|tar|ssh|sudo|docker|make|python|node)(?![-\w./])",
                "support.function.builtin.shell",
            ),
            (
                r"\$\{[^}\n]*\}|\$[A-Za-z_]\w*|\$[0-9@#?$!*-]",
                "variable.other.shell",
            ),
            (r"(?<![-\w.])\d+(?![\w.])", "constant.numeric.shell"),
        ],
    ));
    // The built-in Markdown grammar embeds some thirty languages for fenced
    // blocks; their regexes cost about 17 MB while a `.md` file is shown.
    // This one leaves a block's code plain.
    builder.add(simple_syntax(
        "Markdown",
        &["md", "markdown"],
        "text.html.markdown",
        &[
            (r"^\s*(?:```|~~~)[^\n]*", "markup.raw.block.fence.markdown"),
            (r"^#{1,6}(?:\s[^\n]*)?(?=\n|$)", "markup.heading.markdown"),
            (r"^\s*>[^\n]*", "markup.quote.markdown"),
            (r"<!--.*?(?:-->|(?=\n))", "comment.block.html"),
            (r"`[^`\n]+`", "markup.raw.inline.markdown"),
            (r"\[[^\]\n]*\]\([^)\n]*\)", "markup.underline.link.markdown"),
            (r"\*\*[^*\n]+\*\*|__[^_\n]+__", "markup.bold.markdown"),
            (
                r"^\s*(?:[-*+]|\d+[.)])(?=\s)",
                "punctuation.definition.list.markdown",
            ),
        ],
    ));
    builder.build()
}

fn simple_syntax(
    name: &str,
    extensions: &[&str],
    scope: &str,
    rules: &[(&str, &str)],
) -> SyntaxDefinition {
    let mut main = Context::new(true);
    for (regex, token) in rules {
        let scopes = Scope::new(token).map(|s| vec![s]).unwrap_or_default();
        main.patterns.push(Pattern::Match(MatchPattern::new(
            false,
            (*regex).to_owned(),
            scopes,
            None,
            MatchOperation::None,
            None,
        )));
    }
    SyntaxDefinition {
        name: name.to_owned(),
        file_extensions: extensions.iter().map(|e| (*e).to_owned()).collect(),
        scope: Scope::new(scope).unwrap_or_default(),
        first_line_match: None,
        hidden: false,
        variables: Default::default(),
        // The parser starts in `__start`; with no other context to reach,
        // it is the same as `main`.
        contexts: [
            ("__start".to_owned(), main.clone()),
            ("main".to_owned(), main),
        ]
        .into_iter()
        .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles_of(lang: &str, code: &str) -> Vec<Vec<(String, SyntaxRole)>> {
        let grammar = grammar_for(lang).expect("known language");
        let mut resume = Resume::start(&grammar);
        let (lines, _) = highlight_lines(
            &grammar,
            &mut resume,
            code,
            0,
            true,
            Budget::lines(usize::MAX),
        );
        code.lines()
            .zip(lines)
            .map(|(line, spans)| {
                spans
                    .iter()
                    .map(|s| (line[s.start as usize..s.end as usize].to_owned(), s.role))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn every_language_of_the_first_round_has_a_grammar() {
        for lang in [
            "rust",
            "ts",
            "tsx",
            "javascript",
            "python",
            "json",
            "toml",
            "yaml",
            "bash",
            "powershell",
            "markdown",
            "diff",
            "html",
            "css",
            "go",
            "sql",
        ] {
            assert!(grammar_for(lang).is_some(), "{lang}");
        }
    }

    /// The built-in Markdown grammar embeds some thirty languages for its
    /// fenced blocks, and compiling them costs about 17 MB while a
    /// Markdown file is shown: a `.md` file gets a grammar of its own.
    #[test]
    fn markdown_files_do_not_load_the_languages_of_fenced_blocks() {
        let grammar = grammar_for("md").expect("known language");
        let reachable = grammar.set().syntaxes().len();

        assert!(
            reachable <= 4,
            "the Markdown grammar sits among {reachable} languages"
        );
    }

    #[test]
    fn markdown_headings_code_and_quotes_get_their_roles() {
        let lines = roles_of(
            "md",
            "## Title\n\nUse `cargo test` here.\n```rust\nfn main() {}\n```\n> quoted\n",
        );

        assert_eq!(lines[0], [("## Title".to_owned(), SyntaxRole::Keyword)]);
        assert_eq!(lines[2], [("`cargo test`".to_owned(), SyntaxRole::String)]);
        assert_eq!(lines[3], [("```rust".to_owned(), SyntaxRole::String)]);
        assert_eq!(lines[6], [("> quoted".to_owned(), SyntaxRole::Comment)]);
    }

    /// The built-in shell grammar compiles about 15 MB of regexes; shell
    /// commands are in every session, so they get a light one.
    #[test]
    fn shell_commands_do_not_load_the_full_shell_grammar() {
        let grammar = grammar_for("bash").expect("known language");
        let reachable = grammar.set().syntaxes().len();

        assert!(
            reachable <= 4,
            "the shell grammar sits among {reachable} languages"
        );
    }

    #[test]
    fn shell_words_strings_variables_and_comments_get_their_roles() {
        let lines = roles_of(
            "sh",
            "if [ -f \"$HOME/a\" ]; then echo 'hi' $USER 42; fi # note\n",
        );

        assert_eq!(
            lines[0],
            [
                ("if".to_owned(), SyntaxRole::Keyword),
                ("\"$HOME/a\"".to_owned(), SyntaxRole::String),
                ("then".to_owned(), SyntaxRole::Keyword),
                ("echo".to_owned(), SyntaxRole::Function),
                ("'hi'".to_owned(), SyntaxRole::String),
                ("42".to_owned(), SyntaxRole::Number),
                ("fi".to_owned(), SyntaxRole::Keyword),
                ("# note".to_owned(), SyntaxRole::Comment),
            ]
        );
    }

    #[test]
    fn an_unknown_language_has_no_grammar() {
        assert!(grammar_for("no-such-language").is_none());
        assert!(grammar_for("").is_none());
    }

    #[test]
    fn rust_keywords_strings_and_comments_get_their_roles() {
        let lines = roles_of("rust", "fn main() { let s = \"hi\"; } // note\n");
        let line = &lines[0];
        assert!(
            line.contains(&("fn".to_owned(), SyntaxRole::Keyword)),
            "{line:?}"
        );
        assert!(
            line.contains(&("main".to_owned(), SyntaxRole::Function)),
            "{line:?}"
        );
        assert!(
            line.iter()
                .any(|(t, r)| t.contains("hi") && *r == SyntaxRole::String),
            "{line:?}"
        );
        assert!(
            line.iter()
                .any(|(t, r)| t.contains("note") && *r == SyntaxRole::Comment),
            "{line:?}"
        );
    }

    #[test]
    fn the_written_grammars_colour_their_languages() {
        let toml = roles_of("toml", "[package]\nname = \"navak\" # app\nlto = true\n");
        assert!(
            toml[0].iter().any(|(_, r)| *r == SyntaxRole::Keyword),
            "{toml:?}"
        );
        assert!(
            toml[1]
                .iter()
                .any(|(t, r)| t == "\"navak\"" && *r == SyntaxRole::String),
            "{toml:?}"
        );
        assert!(
            toml[1].iter().any(|(_, r)| *r == SyntaxRole::Comment),
            "{toml:?}"
        );
        assert!(
            toml[2]
                .iter()
                .any(|(t, r)| t == "true" && *r == SyntaxRole::Number),
            "{toml:?}"
        );
        let ps = roles_of("ps1", "Get-ChildItem -Path $env:TEMP # list\n");
        let line = &ps[0];
        assert!(
            line.contains(&("Get-ChildItem".to_owned(), SyntaxRole::Function)),
            "{line:?}"
        );
        assert!(
            line.iter().any(|(_, r)| *r == SyntaxRole::Comment),
            "{line:?}"
        );
    }

    #[test]
    fn highlighting_resumes_where_it_stopped() {
        let grammar = grammar_for("rust").expect("rust");
        let code = "/* one\n two */ fn a() {}\nlet x = 1;\n";
        let mut whole = Resume::start(&grammar);
        let (all, _) = highlight_lines(
            &grammar,
            &mut whole,
            code,
            0,
            true,
            Budget::lines(usize::MAX),
        );
        let mut parts = Resume::start(&grammar);
        let (mut first, at) =
            highlight_lines(&grammar, &mut parts, code, 0, false, Budget::lines(1));
        // The grammars are let go and loaded again between two parts.
        release();
        let grammar = grammar_for("rust").expect("rust");
        let (rest, end) = highlight_lines(
            &grammar,
            &mut parts,
            code,
            at,
            false,
            Budget::lines(usize::MAX),
        );
        first.extend(rest);
        assert_eq!(end, code.len());
        assert_eq!(first, all, "the comment carries over the stop");
    }

    #[test]
    fn a_very_long_line_is_left_plain_and_the_next_one_coloured() {
        let grammar = grammar_for("rust").expect("rust");
        let mut resume = Resume::start(&grammar);
        let code = format!("let s = \"{}\";\nlet n = 1;\n", "x".repeat(100_000));
        let (lines, at) = highlight_lines(
            &grammar,
            &mut resume,
            &code,
            0,
            true,
            Budget::lines(usize::MAX),
        );
        assert_eq!((lines.len(), at), (2, code.len()));
        assert!(
            lines[0].is_empty(),
            "the long line never reaches the grammar"
        );
        assert!(!lines[1].is_empty());
    }

    /// Times the written grammars on lines of 100,000 characters, past the
    /// line limit: `cargo test --release -p navak-app --lib -- --ignored
    /// --nocapture written_grammars_on_huge_lines`.
    #[test]
    #[ignore = "a measurement"]
    fn written_grammars_on_huge_lines() {
        let n = 100_000;
        let cases = [
            ("toml", format!("key = \"{}\n", "\\\"a".repeat(n / 3))),
            ("toml", format!("[{}\n", "a.".repeat(n / 2))),
            ("toml", format!("{} \n", "a".repeat(n))),
            ("toml", format!("x = {}\n", "1".repeat(n))),
            ("toml", format!("x = [{}]\n", "1, ".repeat(n / 3))),
            ("toml", format!("{}\n", "'".repeat(n))),
            ("ps1", format!("\"{}\n", "`a".repeat(n / 2))),
            ("ps1", format!("<#{}\n", "#".repeat(n))),
            ("ps1", format!("{}\n", "-a ".repeat(n / 3))),
            ("ps1", format!("{}\n", "$a".repeat(n / 2))),
            ("ps1", format!("{}\n", "[a".repeat(n / 2))),
            ("ps1", format!("{}\n", "Get-Item ".repeat(n / 9))),
        ];
        for (lang, line) in cases {
            let grammar = grammar_for(lang).expect("written grammar");
            let mut resume = Resume::start(&grammar);
            let started = std::time::Instant::now();
            let spans = highlight_line(&grammar, &mut resume, &line);
            println!(
                "HUGE {lang} {:?}… {} bytes: {:.1} ms, {} spans",
                &line[..12],
                line.len(),
                started.elapsed().as_secs_f64() * 1000.0,
                spans.len()
            );
        }
    }

    #[test]
    fn an_unfinished_line_waits_until_the_block_is_done() {
        let grammar = grammar_for("rust").expect("rust");
        let mut resume = Resume::start(&grammar);
        let (lines, at) = highlight_lines(
            &grammar,
            &mut resume,
            "let a = 1;\nlet b",
            0,
            false,
            Budget::lines(99),
        );
        assert_eq!((lines.len(), at), (1, 11));
        let (lines, at) = highlight_lines(
            &grammar,
            &mut resume,
            "let a = 1;\nlet b",
            at,
            true,
            Budget::lines(99),
        );
        assert_eq!((lines.len(), at), (1, 16));
    }
}

#[cfg(test)]
mod memory {
    use super::*;

    fn private_mb() -> f64 {
        navak_win::process::snapshot()
            .ok()
            .and_then(|s| {
                s.get(std::process::id())
                    .map(|p| p.private_bytes as f64 / 1048576.)
            })
            .unwrap_or(0.)
    }

    /// Private bytes of the process before, after highlighting fourteen
    /// languages twice on `PROBE_THREADS` threads, and after letting the
    /// grammars go: `cargo test -p navak-app --lib -- --ignored
    /// measure_grammar_memory --nocapture`.
    #[test]
    #[ignore]
    fn measure_grammar_memory() {
        let langs = [
            "rust",
            "typescript",
            "python",
            "json",
            "toml",
            "yaml",
            "bash",
            "powershell",
            "go",
            "sql",
            "diff",
            "html",
            "css",
            "markdown",
        ];
        let sample = "fn main() { let s = \"x\"; } // c\n<div class=\"a\">x</div>\nSELECT a FROM b;\n- item\n".repeat(200);
        let before = private_mb();
        let threads: usize = std::env::var("PROBE_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        std::thread::scope(|s| {
            for t in 0..threads {
                let sample = &sample;
                s.spawn(move || {
                    for lang in langs.iter().cycle().skip(t).take(langs.len() * 2) {
                        if let Some(g) = grammar_for(lang) {
                            let mut r = Resume::start(&g);
                            highlight_lines(&g, &mut r, sample, 0, true, Budget::lines(400));
                        }
                    }
                });
            }
        });
        let after = private_mb();
        release();
        let released = private_mb();
        eprintln!(
            "PROBE threads={threads} before={before:.1} after={after:.1} released={released:.1}"
        );
    }

    /// Private bytes while the languages of `PROBE_LANGS` (comma separated)
    /// are highlighted, after each of `PROBE_CYCLES` rounds of loading and
    /// letting them go: `PROBE_LANGS=rs,md cargo test -p navak-app --lib --
    /// --ignored measure_grammar_cycles --nocapture`.
    #[test]
    #[ignore]
    fn measure_grammar_cycles() {
        let langs = std::env::var("PROBE_LANGS").unwrap_or_else(|_| "rs,md".to_owned());
        let cycles: usize = std::env::var("PROBE_CYCLES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5);
        let sample = (0..400)
            .map(|k| {
                format!("    let value_{k} = compute({k}, &mut state); // c\n## Head {k}\n\nText *a* `b`.\n")
            })
            .collect::<String>();
        let before = private_mb();
        for cycle in 0..cycles {
            for lang in langs.split(',') {
                if let Some(g) = grammar_for(lang) {
                    let mut r = Resume::start(&g);
                    highlight_lines(&g, &mut r, &sample, 0, true, Budget::lines(2000));
                }
            }
            let loaded = private_mb();
            release();
            eprintln!(
                "PROBE cycle={cycle} langs={langs} before={before:.1} loaded={loaded:.1} released={:.1}",
                private_mb()
            );
        }
    }
}
