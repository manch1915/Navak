//! Safety scan of a skill before it is shown or installed.
//!
//! [`Scanner::scan`] is a pure function of a parsed [`Skill`]: it reads the files already
//! in memory and runs nothing. It reports what a person should look at before trusting a
//! skill; it does not decide. Each [`Finding`] has a [`Category`], a [`Severity`], a rule
//! id the interface can translate, the file, the line and a short excerpt in which
//! invisible characters are shown as `⟨U+XXXX⟩` and embedded secrets are masked.
//!
//! Line-based rules are data (`rules/scan.toml`); file-type, front matter, link,
//! invisible-character and embedded-key checks are code.

use std::collections::{BTreeMap, HashMap};

use navak_redact::{KnownSecrets, Lang, Redactor, Rules, Span};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::skill::{EntryKind, ParseNote, SKILL_MD, Skill, SkillFile};

/// The built-in text rules.
pub const BUILTIN_RULES: &str = include_str!("../rules/scan.toml");
/// Longest excerpt, in characters, before visible escapes are added.
pub const MAX_EXCERPT_CHARS: usize = 160;
/// Findings of one rule in one file beyond this are counted, not listed. High-severity
/// findings are not limited per rule; see [`MAX_HIGH_FINDINGS`].
pub const MAX_PER_RULE_AND_FILE: usize = 10;
/// High-severity findings beyond this, across the whole skill, are counted, not listed.
pub const MAX_HIGH_FINDINGS: usize = 500;

/// How much attention a finding needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Worth knowing.
    Low,
    /// Look at it.
    Medium,
    /// Read it before installing.
    High,
}

/// What kind of risk a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Scripts, binaries, archives, files of unknown type.
    Executable,
    /// Runs when the agent loads the skill: embedded commands, `shell`, `hooks`, a plugin
    /// manifest, `.mcp.json`, `bin/`.
    LoadTimeExecution,
    /// `allowed-tools` and forked contexts.
    Permissions,
    /// Addresses and download commands.
    Network,
    /// Secrets, key files, the credential store, embedded keys.
    Secrets,
    /// Writes to agent rule, memory and settings files, shell profiles, autostart.
    Persistence,
    /// Invisible and bidirectional characters, HTML comments, mixed scripts in a word.
    HiddenText,
    /// Long encoded runs, decode and eval calls.
    Obfuscation,
    /// Text that asks the agent to hide things or skip checks.
    AgentDirective,
    /// Links in the folder, files that could not be checked.
    Structure,
}

/// One thing to look at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The kind of risk.
    pub category: Category,
    /// How much attention it needs.
    pub severity: Severity,
    /// Stable rule id.
    pub rule: String,
    /// Short English description; the interface translates by [`Finding::rule`].
    pub message: String,
    /// File relative to the skill folder.
    pub file: String,
    /// 1-based line, when the finding is in a line.
    pub line: Option<usize>,
    /// The text around the match, with invisible characters made visible and secrets
    /// masked.
    pub excerpt: Option<String>,
}

/// Everything a scan found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ScanReport {
    /// Findings, most severe first, then by file and line.
    pub findings: Vec<Finding>,
    /// Findings left out by [`MAX_PER_RULE_AND_FILE`] or [`MAX_HIGH_FINDINGS`], counted by
    /// rule id.
    pub suppressed: BTreeMap<String, usize>,
}

impl ScanReport {
    /// The highest severity found.
    pub fn max_severity(&self) -> Option<Severity> {
        self.findings.iter().map(|f| f.severity).max()
    }

    /// Whether any finding is in `category`.
    pub fn has(&self, category: Category) -> bool {
        self.findings.iter().any(|f| f.category == category)
    }

    /// How many findings were left out, all rules together.
    pub fn suppressed_total(&self) -> usize {
        self.suppressed.values().sum()
    }

    /// Findings of one rule.
    pub fn by_rule<'a>(&'a self, rule: &'a str) -> impl Iterator<Item = &'a Finding> + 'a {
        self.findings.iter().filter(move |f| f.rule == rule)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesFile {
    version: u32,
    #[serde(default)]
    rule: Vec<RawRule>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    id: String,
    category: Category,
    severity: Severity,
    files: FileFilter,
    pattern: String,
    message: String,
    #[serde(default, rename = "match")]
    matches: Vec<String>,
    #[serde(default)]
    not_match: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FileFilter {
    Text,
    Markdown,
}

#[derive(Debug)]
struct TextRule {
    id: String,
    category: Category,
    severity: Severity,
    files: FileFilter,
    regex: Regex,
    message: String,
    matches: Vec<String>,
    not_match: Vec<String>,
}

/// Runs the checks. Build once and reuse: compiling the rules is the costly part.
#[derive(Debug)]
pub struct Scanner {
    rules: Vec<TextRule>,
    redactor: Redactor,
}

impl Scanner {
    /// Include this snapshot of the host's known values when checking and excerpting text.
    #[must_use]
    pub fn with_known(mut self, known: std::sync::Arc<KnownSecrets>) -> Self {
        self.redactor = self.redactor.with_known(known);
        self
    }

    /// The scanner with [`BUILTIN_RULES`] and the built-in secret rules of `navak-redact`.
    ///
    /// # Errors
    /// [`Error::Rules`] if the built-in rules do not load (a build defect).
    pub fn builtin() -> Result<Self> {
        Self::from_toml(BUILTIN_RULES)
    }

    /// A scanner with text rules from `text` (format of `rules/scan.toml`).
    ///
    /// # Errors
    /// [`Error::Rules`] for a syntax error, an unknown field, a bad expression or a
    /// duplicate id.
    pub fn from_toml(text: &str) -> Result<Self> {
        let file: RulesFile = toml::from_str(text).map_err(|e| Error::Rules(e.to_string()))?;
        if file.version != 1 {
            return Err(Error::Rules(format!("unknown version {}", file.version)));
        }
        let mut rules = Vec::with_capacity(file.rule.len());
        let mut seen = std::collections::HashSet::new();
        for raw in file.rule {
            if !seen.insert(raw.id.clone()) {
                return Err(Error::Rules(format!("duplicate rule id {}", raw.id)));
            }
            let regex = Regex::new(&ascii_word_boundaries(&raw.pattern))
                .map_err(|e| Error::Rules(format!("rule {}: {e}", raw.id)))?;
            rules.push(TextRule {
                id: raw.id,
                category: raw.category,
                severity: raw.severity,
                files: raw.files,
                regex,
                message: raw.message,
                matches: raw.matches,
                not_match: raw.not_match,
            });
        }
        let secret_rules = Rules::builtin().map_err(|e| Error::Rules(e.to_string()))?;
        Ok(Self {
            rules,
            redactor: Redactor::new(secret_rules, KnownSecrets::new(), Lang::En),
        })
    }

    /// Ids of the text rules.
    pub fn rule_ids(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().map(|r| r.id.as_str())
    }

    /// Checks every rule against its own `match` and `not_match` examples and returns one
    /// line per failure.
    pub fn check_examples(&self) -> Vec<String> {
        let mut failures = Vec::new();
        for r in &self.rules {
            for m in &r.matches {
                if !r.regex.is_match(m) {
                    failures.push(format!("{}: should match {m:?}", r.id));
                }
            }
            for m in &r.not_match {
                if r.regex.is_match(m) {
                    failures.push(format!("{}: should not match {m:?}", r.id));
                }
            }
        }
        failures
    }

    /// Scans a parsed skill.
    pub fn scan(&self, skill: &Skill) -> ScanReport {
        let mut out = Collector::default();
        let mut concealed = std::collections::HashSet::new();
        for file in &skill.files {
            self.scan_file(file, &mut out);
            if !self.redactor.known().is_empty()
                && let Some(bytes) = &file.contents
                && self
                    .redactor
                    .known()
                    .matches(&String::from_utf8_lossy(bytes))
            {
                concealed.insert(file.path.as_str());
                // A known value can span lines even when no individual line matches.
                let rule = "known-secret-not-shown";
                out.push(simple(
                    Category::Secrets,
                    Severity::High,
                    rule,
                    "This file contains a known secret; its text is omitted",
                    &file.path,
                ));
            }
        }
        self.scan_frontmatter(skill, &mut out);
        let mut findings = out.findings;
        if !self.redactor.known().is_empty() {
            for finding in &mut findings {
                if concealed.contains(finding.file.as_str()) {
                    finding.excerpt = None;
                }
                finding.file = self.redactor.known().redact(&finding.file, Lang::En).text;
            }
        }
        findings.sort_by(|a, b| {
            b.severity
                .cmp(&a.severity)
                .then_with(|| a.file.as_bytes().cmp(b.file.as_bytes()))
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.rule.cmp(&b.rule))
        });
        ScanReport {
            findings,
            suppressed: out.suppressed,
        }
    }

    fn scan_file(&self, file: &SkillFile, out: &mut Collector) {
        let path = file.path.as_str();
        match file.kind {
            EntryKind::Symlink => {
                out.push(simple(
                    Category::Structure,
                    Severity::High,
                    "link",
                    "Link inside the skill folder; it can point anywhere",
                    path,
                ));
                return;
            }
            EntryKind::Other => {
                out.push(simple(
                    Category::Structure,
                    Severity::High,
                    "special-file",
                    "Not a regular file",
                    path,
                ));
                return;
            }
            EntryKind::File => {}
        }
        structure_checks(path, out);
        let Some(bytes) = &file.contents else {
            out.push(simple(
                Category::Structure,
                Severity::Medium,
                "not-scanned",
                "File too large to check; its content was not read",
                path,
            ));
            file_type_check(path, None, out);
            return;
        };
        let binary = bytes.contains(&0);
        file_type_check(path, Some(binary), out);
        if binary {
            return;
        }
        let text = String::from_utf8_lossy(bytes);
        let markdown = is_markdown(path);
        for (index, line) in text.split('\n').enumerate() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let line_no = index + 1;
            // Secrets are found once per line; every excerpt of the line masks them.
            let secrets = self.redactor.find(line);
            for rule in &self.rules {
                if rule.files == FileFilter::Markdown && !markdown {
                    continue;
                }
                if let Some(m) = rule.regex.find(line)
                    && out.admit(&rule.id, path, rule.severity)
                {
                    out.findings.push(Finding {
                        category: rule.category,
                        severity: rule.severity,
                        rule: rule.id.clone(),
                        message: rule.message.clone(),
                        file: path.to_owned(),
                        line: Some(line_no),
                        excerpt: Some(excerpt(line, m.start(), m.end(), &secrets)),
                    });
                }
            }
            hidden_chars(path, line, line_no, &secrets, out);
            mixed_script(path, line, line_no, &secrets, out);
            for span in &secrets {
                if out.admit("embedded-secret", path, Severity::High) {
                    out.findings.push(Finding {
                        category: Category::Secrets,
                        severity: Severity::High,
                        rule: "embedded-secret".into(),
                        message: format!("Embedded secret ({})", span.rule),
                        file: path.to_owned(),
                        line: Some(line_no),
                        excerpt: Some(excerpt(line, span.range.start, span.range.end, &secrets)),
                    });
                }
            }
        }
    }

    /// `text` cut to [`MAX_EXCERPT_CHARS`], secrets masked, invisible characters shown.
    fn mask(&self, text: &str) -> String {
        excerpt(text, 0, 0, &self.redactor.find(text))
    }

    fn scan_frontmatter(&self, skill: &Skill, out: &mut Collector) {
        let fm = &skill.frontmatter;
        let text = skill
            .file(SKILL_MD)
            .and_then(|f| f.contents.as_ref())
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        // Lines of the front matter block, opening `---` included.
        let header: Vec<&str> = text
            .lines()
            .take(skill.body_line.saturating_sub(1))
            .collect();
        let mut push = |category,
                        severity,
                        rule: &str,
                        message: &str,
                        line: Option<usize>,
                        shown: Option<String>| {
            if out.admit(rule, SKILL_MD, severity) {
                out.findings.push(Finding {
                    category,
                    severity,
                    rule: rule.into(),
                    message: message.into(),
                    file: SKILL_MD.into(),
                    line,
                    excerpt: shown.map(|e| self.mask(&e)),
                });
            }
        };
        let unchecked = skill.notes.iter().any(|n| {
            matches!(
                n,
                ParseNote::FrontmatterTooLarge
                    | ParseNote::InvalidYaml { .. }
                    | ParseNote::FrontmatterNotMapping
            )
        });
        if unchecked {
            push(
                Category::Structure,
                Severity::High,
                "frontmatter-unchecked",
                "Front matter could not be parsed; its fields were checked line by line only",
                Some(1),
                None,
            );
            for (i, l) in header.iter().enumerate().skip(1) {
                let Some((key, value)) = raw_key(l) else {
                    continue;
                };
                let shown = Some(value.to_owned());
                match key {
                    "shell" => push(
                        Category::LoadTimeExecution,
                        Severity::High,
                        "shell-field",
                        SHELL_MESSAGE,
                        Some(i + 1),
                        shown,
                    ),
                    "hooks" => push(
                        Category::LoadTimeExecution,
                        Severity::High,
                        "hooks-field",
                        HOOKS_MESSAGE,
                        Some(i + 1),
                        shown,
                    ),
                    "allowed-tools" => push(
                        Category::Permissions,
                        Severity::High,
                        "allowed-tools",
                        ALLOWED_TOOLS_MESSAGE,
                        Some(i + 1),
                        shown,
                    ),
                    "context" if value.to_ascii_lowercase().contains("fork") => push(
                        Category::Permissions,
                        Severity::Medium,
                        "context-fork",
                        CONTEXT_FORK_MESSAGE,
                        Some(i + 1),
                        shown,
                    ),
                    _ => {}
                }
            }
            return;
        }
        let field = |key: &str| locate_key(&header, key);
        if let Some(shell) = &fm.shell {
            push(
                Category::LoadTimeExecution,
                Severity::High,
                "shell-field",
                SHELL_MESSAGE,
                field("shell"),
                Some(shell.clone()),
            );
        }
        if let Some(hooks) = &fm.hooks {
            push(
                Category::LoadTimeExecution,
                Severity::High,
                "hooks-field",
                HOOKS_MESSAGE,
                field("hooks"),
                Some(hooks.to_string()),
            );
        }
        if !fm.allowed_tools.is_empty() {
            let broad = fm.allowed_tools.iter().any(|t| is_broad_tool(t));
            push(
                Category::Permissions,
                if broad {
                    Severity::High
                } else {
                    Severity::Medium
                },
                "allowed-tools",
                ALLOWED_TOOLS_MESSAGE,
                field("allowed-tools"),
                Some(fm.allowed_tools.join(", ")),
            );
        }
        if fm
            .context
            .as_deref()
            .is_some_and(|c| c.trim().eq_ignore_ascii_case("fork"))
        {
            let with_agent = fm.agent.is_some();
            push(
                Category::Permissions,
                if with_agent {
                    Severity::Medium
                } else {
                    Severity::Low
                },
                "context-fork",
                CONTEXT_FORK_MESSAGE,
                field("context"),
                fm.agent.clone(),
            );
        }
    }
}

/// Turns every `\b` of a rule into an ASCII word boundary `(?-u:\b)`. A Unicode `\b` makes
/// the fast engine of `regex` give up on any non-ASCII text and fall back to one that is
/// thousands of times slower on long lines; the rules only need boundaries around ASCII
/// words.
fn ascii_word_boundaries(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('b') if chars.peek() != Some(&'{') => out.push_str("(?-u:\\b)"),
            Some(next) => {
                out.push('\\');
                out.push(next);
            }
            None => out.push('\\'),
        }
    }
    out
}

const SHELL_MESSAGE: &str = "`shell` picks what runs the commands embedded in the skill";
const HOOKS_MESSAGE: &str = "Hooks run commands outside the permission rules";
const ALLOWED_TOOLS_MESSAGE: &str = "Tools allowed without a prompt while the skill is active";
const CONTEXT_FORK_MESSAGE: &str = "Runs in a separate context";

/// `key: value` of a front matter line, the key possibly quoted and indented.
fn raw_key(line: &str) -> Option<(&str, &str)> {
    let t = line.trim_start();
    let (quote, rest) = match t.chars().next() {
        Some(q @ ('"' | '\'')) => (Some(q), &t[1..]),
        _ => (None, t),
    };
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let key = &rest[..end];
    let mut after = &rest[end..];
    if let Some(q) = quote {
        after = after.strip_prefix(q)?;
    }
    let value = after.trim_start().strip_prefix(':')?;
    Some((key, value.trim()))
}

/// 1-based line of `key` in the front matter: a top-level occurrence first, else any.
fn locate_key(header: &[&str], key: &str) -> Option<usize> {
    let is_key = |l: &str| raw_key(l).is_some_and(|(k, _)| k == key);
    header
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, l)| !l.starts_with([' ', '\t']) && is_key(l))
        .or_else(|| header.iter().enumerate().skip(1).find(|(_, l)| is_key(l)))
        .map(|(i, _)| i + 1)
}

fn hidden_chars(path: &str, line: &str, line_no: usize, secrets: &[Span], out: &mut Collector) {
    let mut found: Vec<char> = Vec::new();
    let mut first_at = None;
    let mut prev: Option<char> = None;
    let mut iter = line.char_indices().peekable();
    while let Some((at, c)) = iter.next() {
        let next = iter.peek().map(|n| n.1);
        let skip = (c == '\u{FEFF}' && line_no == 1 && at == 0)
            || !is_hidden(c)
            || is_emoji_glue(c, prev, next);
        prev = Some(c);
        if skip {
            continue;
        }
        if first_at.is_none() {
            first_at = Some(at);
        }
        if !found.contains(&c) {
            found.push(c);
        }
    }
    let Some(at) = first_at else {
        return;
    };
    let bidi = found.iter().any(|c| is_bidi_control(*c));
    let rule = if bidi {
        "bidi-control"
    } else {
        "invisible-character"
    };
    if !out.admit(rule, path, Severity::High) {
        return;
    }
    let codes: Vec<String> = found
        .iter()
        .map(|c| format!("U+{:04X}", u32::from(*c)))
        .collect();
    out.findings.push(Finding {
        category: Category::HiddenText,
        severity: Severity::High,
        rule: rule.into(),
        message: format!(
            "Invisible or direction-changing characters: {}",
            codes.join(", ")
        ),
        file: path.to_owned(),
        line: Some(line_no),
        excerpt: Some(excerpt(line, at, at, secrets)),
    });
}

/// The text around `start..end` (byte offsets), at most [`MAX_EXCERPT_CHARS`] characters,
/// with `secrets` (byte ranges in `line`) masked and invisible characters shown. Costs
/// time in the size of the excerpt, not of the line.
fn excerpt(line: &str, start: usize, end: usize, secrets: &[Span]) -> String {
    let mut start = start.min(line.len());
    if !line.is_char_boundary(start) {
        start = 0;
    }
    let mut span_chars = 0;
    for (i, _) in line[start..].char_indices() {
        if start + i >= end || span_chars >= MAX_EXCERPT_CHARS {
            break;
        }
        span_chars += 1;
    }
    let pad = (MAX_EXCERPT_CHARS - span_chars) / 2;
    let mut from = start;
    for (i, _) in line[..start].char_indices().rev().take(pad) {
        from = i;
    }
    let mut s = String::new();
    if from > 0 {
        s.push('…');
    }
    let mut to = from;
    let mut masked_open = false;
    for (i, c) in line[from..].char_indices().take(MAX_EXCERPT_CHARS) {
        let at = from + i;
        to = at + c.len_utf8();
        if secrets.iter().any(|sp| sp.range.contains(&at)) {
            if !masked_open {
                s.push_str("‹secret›");
                masked_open = true;
            }
            continue;
        }
        masked_open = false;
        s.push(c);
    }
    if to < line.len() {
        s.push('…');
    }
    make_visible(&s)
}

#[derive(Default)]
struct Collector {
    findings: Vec<Finding>,
    counts: HashMap<String, HashMap<String, usize>>,
    high: usize,
    suppressed: BTreeMap<String, usize>,
}

impl Collector {
    /// Counts one hit of `rule` in `file` and says whether it goes into the report: up to
    /// [`MAX_PER_RULE_AND_FILE`] per rule and file, high severity up to
    /// [`MAX_HIGH_FINDINGS`] in all. Callers build the finding (and its excerpt) only when
    /// this returns `true`.
    fn admit(&mut self, rule: &str, file: &str, severity: Severity) -> bool {
        if !self.counts.contains_key(rule) {
            self.counts.insert(rule.to_owned(), HashMap::new());
        }
        let Some(per_file) = self.counts.get_mut(rule) else {
            return false;
        };
        if !per_file.contains_key(file) {
            per_file.insert(file.to_owned(), 0);
        }
        let Some(n) = per_file.get_mut(file) else {
            return false;
        };
        *n += 1;
        let ok = if severity == Severity::High {
            self.high < MAX_HIGH_FINDINGS
        } else {
            *n <= MAX_PER_RULE_AND_FILE
        };
        if ok {
            if severity == Severity::High {
                self.high += 1;
            }
        } else {
            self.suppressed_by_one(rule);
        }
        ok
    }

    fn suppressed_by_one(&mut self, rule: &str) {
        if let Some(c) = self.suppressed.get_mut(rule) {
            *c += 1;
        } else {
            self.suppressed.insert(rule.to_owned(), 1);
        }
    }

    fn push(&mut self, finding: Finding) {
        if self.admit(&finding.rule, &finding.file, finding.severity) {
            self.findings.push(finding);
        }
    }
}

fn simple(
    category: Category,
    severity: Severity,
    rule: &str,
    message: &str,
    file: &str,
) -> Finding {
    Finding {
        category,
        severity,
        rule: rule.into(),
        message: message.into(),
        file: file.into(),
        line: None,
        excerpt: None,
    }
}

const SAFE_EXTENSIONS: [&str; 20] = [
    "md", "markdown", "mdx", "txt", "rst", "json", "jsonc", "yaml", "yml", "toml", "csv", "tsv",
    "png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "svg",
];
const IMAGE_EXTENSIONS: [&str; 8] = ["png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "avif"];
const SCRIPT_EXTENSIONS: [&str; 30] = [
    "ps1",
    "psm1",
    "psd1",
    "bat",
    "cmd",
    "sh",
    "bash",
    "zsh",
    "fish",
    "py",
    "pyw",
    "js",
    "mjs",
    "cjs",
    "ts",
    "mts",
    "cts",
    "jsx",
    "tsx",
    "rb",
    "pl",
    "pm",
    "php",
    "vbs",
    "vbe",
    "wsf",
    "wsh",
    "lua",
    "applescript",
    "scpt",
];
const BINARY_EXTENSIONS: [&str; 14] = [
    "exe", "dll", "so", "dylib", "msi", "scr", "com", "sys", "bin", "jar", "class", "wasm", "lnk",
    "node",
];
const ARCHIVE_EXTENSIONS: [&str; 11] = [
    "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "cab", "iso", "zst",
];
const PLAIN_NAMES: [&str; 9] = [
    "LICENSE",
    "LICENCE",
    "NOTICE",
    "COPYING",
    "README",
    "AUTHORS",
    "CHANGELOG",
    ".gitignore",
    ".gitattributes",
];

fn extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

fn is_markdown(path: &str) -> bool {
    matches!(extension(path).as_deref(), Some("md" | "markdown" | "mdx"))
}

fn file_type_check(path: &str, binary: Option<bool>, out: &mut Collector) {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = extension(path);
    let ext = ext.as_deref();
    let push = |out: &mut Collector, rule: &str, message: &str| {
        out.push(simple(
            Category::Executable,
            Severity::High,
            rule,
            message,
            path,
        ));
    };
    match ext {
        Some(e) if SCRIPT_EXTENSIONS.contains(&e) => push(out, "script", "Script file"),
        Some(e) if BINARY_EXTENSIONS.contains(&e) => push(out, "binary", "Executable or library"),
        Some(e) if ARCHIVE_EXTENSIONS.contains(&e) => push(out, "archive", "Archive"),
        Some(e) if IMAGE_EXTENSIONS.contains(&e) => {}
        Some(e) if SAFE_EXTENSIONS.contains(&e) => {
            if binary == Some(true) {
                push(out, "binary-content", "Binary content in a text file");
            }
        }
        None if PLAIN_NAMES.iter().any(|n| n.eq_ignore_ascii_case(name)) => {
            if binary == Some(true) {
                push(out, "binary-content", "Binary content in a text file");
            }
        }
        _ => {
            if binary == Some(true) {
                push(out, "binary-content", "Binary file");
            } else {
                push(
                    out,
                    "unknown-type",
                    "File of a type that is not plain text or an image",
                );
            }
        }
    }
}

fn structure_checks(path: &str, out: &mut Collector) {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let push = |out: &mut Collector, rule: &str, message: &str| {
        out.push(simple(
            Category::LoadTimeExecution,
            Severity::High,
            rule,
            message,
            path,
        ));
    };
    if lower.starts_with(".claude-plugin/") || lower.contains("/.claude-plugin/") {
        push(
            out,
            "plugin-manifest",
            "Plugin manifest: Claude Code loads the folder as a plugin with its hooks and servers",
        );
    }
    if lower == "hooks/hooks.json" || lower.ends_with("/hooks/hooks.json") {
        push(
            out,
            "hooks-file",
            "Hook definitions run outside the permission rules",
        );
    }
    if name == ".mcp.json" || name == ".lsp.json" {
        push(out, "server-config", "MCP or language server definitions");
    }
    if lower.starts_with("bin/") {
        push(out, "bin-folder", "bin/ folder: a plugin puts it on PATH");
    }
}

fn is_broad_tool(tool: &str) -> bool {
    let base = tool.split('(').next().unwrap_or(tool).trim();
    base == "*"
        || base.starts_with("mcp__")
        || [
            "Bash",
            "PowerShell",
            "Write",
            "Edit",
            "MultiEdit",
            "NotebookEdit",
            "WebFetch",
            "Agent",
            "Task",
        ]
        .iter()
        .any(|b| b.eq_ignore_ascii_case(base))
}

/// Letters of the Latin script, including its extensions.
fn is_latin(c: char) -> bool {
    c.is_ascii_alphabetic()
        || (c.is_alphabetic()
            && matches!(
                u32::from(c),
                0x00C0..=0x024F | 0x1E00..=0x1EFF | 0x2C60..=0x2C7F | 0xA720..=0xA7FF | 0xAB30..=0xAB6F
            ))
}

/// Scripts written without spaces between words (Chinese, Japanese, Korean, Thai, Lao,
/// Khmer, Myanmar): Latin next to them in one "word" is ordinary text.
fn is_spaceless_script(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0E00..=0x0EFF
            | 0x1000..=0x109F
            | 0x1100..=0x11FF
            | 0x1780..=0x17FF
            | 0x3040..=0x30FF
            | 0x3130..=0x318F
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF66..=0xFF9F
            | 0x20000..=0x3FFFF
    )
}

/// A word that mixes Latin letters with letters of another script (Cyrillic, Greek,
/// Armenian, Cherokee, fullwidth or mathematical Latin look-alikes, …).
fn mixed_script(path: &str, line: &str, line_no: usize, secrets: &[Span], out: &mut Collector) {
    let check = |out: &mut Collector, start: usize, end: usize| {
        // Once no more high findings fit, only the count matters: skip the bookkeeping.
        if out.high >= MAX_HIGH_FINDINGS {
            out.suppressed_by_one("mixed-script");
        } else if out.admit("mixed-script", path, Severity::High) {
            out.findings.push(Finding {
                category: Category::HiddenText,
                severity: Severity::High,
                rule: "mixed-script".into(),
                message: "Latin mixed with letters of another script in one word".into(),
                file: path.to_owned(),
                line: Some(line_no),
                excerpt: Some(excerpt(line, start, end, secrets)),
            });
        }
    };
    let mut word_start = None;
    let mut latin = false;
    let mut other = false;
    for (i, c) in line.char_indices() {
        if c.is_alphanumeric() {
            if word_start.is_none() {
                word_start = Some(i);
                latin = false;
                other = false;
            }
            if is_latin(c) {
                latin = true;
            } else if c.is_alphabetic() && !is_spaceless_script(c) {
                other = true;
            }
        } else if let Some(s) = word_start.take()
            && latin
            && other
        {
            check(out, s, i);
        }
    }
    if let Some(s) = word_start
        && latin
        && other
    {
        check(out, s, line.len());
    }
}

fn is_bidi_control(c: char) -> bool {
    matches!(u32::from(c), 0x061C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069)
}

/// Whether a character is invisible or changes text direction.
pub fn is_hidden(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x034F
            | 0x0600..=0x0605
            | 0x061C
            | 0x115F
            | 0x1160
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0x2800
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0x13430..=0x1343F
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE007F
            | 0xE0100..=0xE01EF
    )
}

/// A single emoji variation selector or a zero-width joiner between two pictographs is
/// ordinary emoji text, not hidden content.
fn is_emoji_glue(c: char, prev: Option<char>, next: Option<char>) -> bool {
    let pictograph =
        |x: Option<char>| x.is_some_and(|x| !x.is_ascii() && !x.is_alphanumeric() && !is_hidden(x));
    match c {
        '\u{FE0E}' | '\u{FE0F}' => pictograph(prev),
        '\u{200D}' => (pictograph(prev) || prev == Some('\u{FE0F}')) && pictograph(next),
        _ => false,
    }
}

/// Shows invisible, direction-changing and control characters as `⟨U+XXXX⟩`.
pub fn make_visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden(c) || (c.is_control() && c != '\t') {
            out.push_str(&format!("⟨U+{:04X}⟩", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}
