//! Parsing a skill folder.
//!
//! [`read_skill_dir`] walks a folder without following links, loads files up to the
//! [`ReadLimits`] and parses `SKILL.md`; [`parse_skill_md`] parses the text alone. Anything
//! malformed becomes a [`ParseNote`]: a skill with broken front matter still gets a name
//! (its folder) and a file list, so it can be shown and checked.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::fsutil::{self, Links, WalkOptions};

/// The file every skill folder has at its top.
pub const SKILL_MD: &str = "SKILL.md";
/// Front matter larger than this is not parsed.
pub const MAX_FRONTMATTER_BYTES: usize = 64 * 1024;
/// Longest `name` the Agent Skills standard allows.
pub const MAX_NAME_CHARS: usize = 64;
/// Longest `description` the Agent Skills standard allows.
pub const MAX_DESCRIPTION_CHARS: usize = 1024;
/// Longest `compatibility` the Agent Skills standard allows.
pub const MAX_COMPATIBILITY_CHARS: usize = 500;
/// Claude Code cuts `description` plus `when_to_use` in the skill listing at this many
/// characters.
pub const CLAUDE_LISTING_CHARS: usize = 1536;

/// How much of a folder is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadLimits {
    /// Most files listed; the rest are left out with [`ParseNote::TooManyFiles`].
    pub max_files: usize,
    /// Most folder levels entered.
    pub max_depth: usize,
    /// Files larger than this are listed with their size but not loaded.
    pub max_file_bytes: u64,
    /// Once this many bytes are loaded, further files are listed but not loaded.
    pub max_total_bytes: u64,
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            max_files: 2000,
            max_depth: 16,
            max_file_bytes: 2 * 1024 * 1024,
            max_total_bytes: 32 * 1024 * 1024,
        }
    }
}

/// What a listed entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A symbolic link or junction; never followed when reading a skill.
    Symlink,
    /// Anything else (a device, a socket).
    Other,
}

/// One file of a skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    /// Path relative to the skill folder, `/`-separated.
    pub path: String,
    /// Size in bytes (0 for links).
    pub size: u64,
    /// What it is.
    pub kind: EntryKind,
    /// The bytes, or `None` when the file is a link, too large, or past the total budget.
    pub contents: Option<Vec<u8>>,
}

impl SkillFile {
    /// A regular file with its bytes.
    pub fn new(path: impl Into<String>, contents: Vec<u8>) -> Self {
        Self {
            path: path.into(),
            size: contents.len() as u64,
            kind: EntryKind::File,
            contents: Some(contents),
        }
    }
}

/// Something malformed or left out while reading a skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParseNote {
    /// `SKILL.md` does not start with a `---` line.
    NoFrontmatter,
    /// The opening `---` has no closing line.
    UnclosedFrontmatter,
    /// The front matter is larger than [`MAX_FRONTMATTER_BYTES`] and was not parsed.
    FrontmatterTooLarge,
    /// The front matter is not valid YAML.
    InvalidYaml {
        /// The parser's message, shortened.
        message: String,
    },
    /// The front matter is valid YAML but not a mapping.
    FrontmatterNotMapping,
    /// A known field has a value of the wrong type and was ignored.
    WrongType {
        /// The field.
        field: String,
        /// What was expected.
        expected: &'static str,
    },
    /// `SKILL.md` is not valid UTF-8; it was read with replacement characters.
    NotUtf8,
    /// `SKILL.md` is larger than the file limit; only its start was parsed.
    SkillMdTruncated,
    /// A file was listed but not loaded.
    NotLoaded {
        /// The file.
        path: String,
        /// Its size.
        size: u64,
    },
    /// More files than the limit; the rest were left out.
    TooManyFiles(usize),
    /// A folder deeper than the limit was left out.
    TooDeep(String),
    /// A file or folder could not be read.
    Unreadable(String),
    /// A file name is not valid Unicode and was left out.
    BadFileName(String),
    /// No `name` field; the folder name is used.
    NameMissing,
    /// `name` does not follow the standard.
    NameInvalid {
        /// The name.
        name: String,
        /// Which rule it breaks.
        reason: &'static str,
    },
    /// `name` differs from the folder name.
    NameDiffersFromFolder {
        /// The `name` field.
        name: String,
        /// The folder.
        folder: String,
    },
    /// No `description` field; the first line of the body is used.
    DescriptionMissing,
    /// `description` is longer than [`MAX_DESCRIPTION_CHARS`].
    DescriptionTooLong(usize),
    /// `compatibility` is longer than [`MAX_COMPATIBILITY_CHARS`].
    CompatibilityTooLong(usize),
}

/// Front matter fields that matter for the skills screen and the safety scan.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Frontmatter {
    /// `name`.
    pub name: Option<String>,
    /// `description`.
    pub description: Option<String>,
    /// `when_to_use` (Claude Code), added to the description in the listing.
    pub when_to_use: Option<String>,
    /// `disable-model-invocation` (Claude Code): only a manual `/name` call.
    pub disable_model_invocation: Option<bool>,
    /// `user-invocable` (Claude Code): `false` hides it from the `/` menu.
    pub user_invocable: Option<bool>,
    /// `allowed-tools`: tools allowed without a prompt while the skill is active.
    pub allowed_tools: Vec<String>,
    /// `disallowed-tools` (Claude Code).
    pub disallowed_tools: Vec<String>,
    /// `model` (Claude Code).
    pub model: Option<String>,
    /// `effort` (Claude Code).
    pub effort: Option<String>,
    /// `context` (Claude Code), for example `fork`.
    pub context: Option<String>,
    /// `agent` (Claude Code).
    pub agent: Option<String>,
    /// `background` (Claude Code).
    pub background: Option<bool>,
    /// `shell` (Claude Code): what runs the commands embedded in the body.
    pub shell: Option<String>,
    /// `hooks` (Claude Code), as written.
    pub hooks: Option<Value>,
    /// `paths` (Claude Code): load the skill for matching files.
    pub paths: Vec<String>,
    /// `license`.
    pub license: Option<String>,
    /// `compatibility`.
    pub compatibility: Option<String>,
    /// `metadata`, values turned into strings.
    pub metadata: BTreeMap<String, String>,
    /// Every other top-level field, as written.
    pub extra: BTreeMap<String, Value>,
}

/// `SKILL.md` split into front matter and body.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSkillMd {
    /// The fields.
    pub frontmatter: Frontmatter,
    /// The text after the front matter.
    pub body: String,
    /// 1-based line number of the first body line in the file.
    pub body_line: usize,
    /// Whatever was malformed.
    pub notes: Vec<ParseNote>,
}

/// A parsed skill folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    /// The folder name.
    pub folder: String,
    /// The name the agents use: `name` from the front matter, else the folder name.
    pub name: String,
    /// `description`, else the first line of the body.
    pub description: String,
    /// All front matter fields.
    pub frontmatter: Frontmatter,
    /// The `SKILL.md` body.
    pub body: String,
    /// 1-based line of the first body line in `SKILL.md`.
    pub body_line: usize,
    /// Every file, sorted by path bytes.
    pub files: Vec<SkillFile>,
    /// Whatever was malformed or left out.
    pub notes: Vec<ParseNote>,
}

impl Skill {
    /// Characters Claude Code spends on this skill in its listing: description plus
    /// `when_to_use`, cut at [`CLAUDE_LISTING_CHARS`].
    pub fn listing_chars(&self) -> usize {
        let when = self
            .frontmatter
            .when_to_use
            .as_deref()
            .map_or(0, |w| w.chars().count());
        (self.description.chars().count() + when).min(CLAUDE_LISTING_CHARS)
    }

    /// Characters of the body, loaded when the skill is used.
    pub fn body_chars(&self) -> usize {
        self.body.chars().count()
    }

    /// The file at `path`, if listed.
    pub fn file(&self, path: &str) -> Option<&SkillFile> {
        self.files.iter().find(|f| f.path == path)
    }

    /// Total size of all files.
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

/// Reads and parses a skill folder.
///
/// # Errors
/// [`Error::Io`] when the folder cannot be listed, [`Error::MissingSkillMd`] when it has no
/// `SKILL.md`. Everything else is a note.
pub fn read_skill_dir(dir: &Path, limits: &ReadLimits) -> Result<Skill> {
    let (entries, mut notes) = fsutil::walk(
        dir,
        &WalkOptions {
            max_depth: limits.max_depth,
            max_entries: limits.max_files,
            links: Links::Record,
            skip_dirs: &[".git"],
        },
    )?;
    let mut files = Vec::with_capacity(entries.len());
    let mut loaded: u64 = 0;
    let mut skill_md_prefix = None;
    for entry in entries {
        let mut contents = None;
        if entry.kind == EntryKind::File {
            let fits = entry.size <= limits.max_file_bytes
                && loaded.saturating_add(entry.size) <= limits.max_total_bytes;
            if fits {
                match read_limited(&entry.path, limits.max_file_bytes) {
                    Ok(Some(bytes)) => {
                        loaded = loaded.saturating_add(bytes.len() as u64);
                        contents = Some(bytes);
                    }
                    Ok(None) => notes.push(ParseNote::NotLoaded {
                        path: entry.rel.clone(),
                        size: entry.size,
                    }),
                    Err(_) => notes.push(ParseNote::Unreadable(entry.rel.clone())),
                }
            } else {
                notes.push(ParseNote::NotLoaded {
                    path: entry.rel.clone(),
                    size: entry.size,
                });
                if entry.rel == SKILL_MD {
                    skill_md_prefix = read_prefix(&entry.path, limits.max_file_bytes).ok();
                }
            }
        }
        files.push(SkillFile {
            path: entry.rel,
            size: entry.size,
            kind: entry.kind,
            contents,
        });
    }
    let folder = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut skill =
        build(&folder, files, skill_md_prefix).ok_or(Error::MissingSkillMd(dir.into()))?;
    notes.append(&mut skill.notes);
    skill.notes = notes;
    Ok(skill)
}

/// Builds a [`Skill`] from files already in memory (a fetched folder).
///
/// # Errors
/// [`Error::MissingSkillMd`] when no loaded `SKILL.md` is among `files`.
pub fn skill_from_files(folder: &str, mut files: Vec<SkillFile>) -> Result<Skill> {
    files.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    build(folder, files, None).ok_or_else(|| Error::MissingSkillMd(folder.into()))
}

fn build(folder: &str, files: Vec<SkillFile>, skill_md_prefix: Option<Vec<u8>>) -> Option<Skill> {
    let skill_md = files
        .iter()
        .find(|f| f.path == SKILL_MD && f.kind == EntryKind::File)?;
    let (bytes, truncated) = match (&skill_md.contents, skill_md_prefix) {
        (Some(b), _) => (b.clone(), false),
        (None, Some(prefix)) => (prefix, true),
        (None, None) => return None,
    };
    let mut parsed = parse_skill_md(&bytes);
    if truncated {
        parsed.notes.push(ParseNote::SkillMdTruncated);
    }
    let fm = parsed.frontmatter;
    let mut notes = parsed.notes;
    let name = match &fm.name {
        Some(n) if !n.trim().is_empty() => {
            let n = n.trim().to_owned();
            if let Err(reason) = validate_name(&n) {
                notes.push(ParseNote::NameInvalid {
                    name: n.clone(),
                    reason,
                });
            }
            if n != folder {
                notes.push(ParseNote::NameDiffersFromFolder {
                    name: n.clone(),
                    folder: folder.to_owned(),
                });
            }
            n
        }
        _ => {
            notes.push(ParseNote::NameMissing);
            folder.to_owned()
        }
    };
    let description = match &fm.description {
        Some(d) if !d.trim().is_empty() => {
            let n = d.chars().count();
            if n > MAX_DESCRIPTION_CHARS {
                notes.push(ParseNote::DescriptionTooLong(n));
            }
            d.trim().to_owned()
        }
        _ => {
            notes.push(ParseNote::DescriptionMissing);
            first_line(&parsed.body)
        }
    };
    if let Some(c) = &fm.compatibility {
        let n = c.chars().count();
        if n > MAX_COMPATIBILITY_CHARS {
            notes.push(ParseNote::CompatibilityTooLong(n));
        }
    }
    Some(Skill {
        folder: folder.to_owned(),
        name,
        description,
        frontmatter: fm,
        body: parsed.body,
        body_line: parsed.body_line,
        files,
        notes,
    })
}

fn first_line(body: &str) -> String {
    body.lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(MAX_DESCRIPTION_CHARS).collect())
        .unwrap_or_default()
}

/// Reads a whole file if it is at most `limit` bytes; `None` if it is larger.
pub(crate) fn read_limited(path: &Path, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        Ok(None)
    } else {
        Ok(Some(buf))
    }
}

fn read_prefix(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(limit).read_to_end(&mut buf)?;
    Ok(buf)
}

/// Checks a skill name against the Agent Skills standard: 1 to 64 characters of
/// `a-z`, `0-9` and `-`, not starting or ending with `-`, no `--`.
///
/// # Errors
/// The rule the name breaks.
pub fn validate_name(name: &str) -> std::result::Result<(), &'static str> {
    if name.is_empty() {
        return Err("empty");
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err("longer than 64 characters");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err("only a-z, 0-9 and - are allowed");
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Err("starts or ends with -");
    }
    if name.contains("--") {
        return Err("contains --");
    }
    Ok(())
}

/// Splits `SKILL.md` into front matter and body. Never fails: problems are notes.
pub fn parse_skill_md(bytes: &[u8]) -> ParsedSkillMd {
    let mut notes = Vec::new();
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => std::borrow::Cow::Borrowed(t),
        Err(_) => {
            notes.push(ParseNote::NotUtf8);
            String::from_utf8_lossy(bytes)
        }
    };
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let mut lines = text.split_inclusive('\n');
    let opening = lines.next().unwrap_or("");
    if opening.trim_end() != "---" {
        notes.push(ParseNote::NoFrontmatter);
        return ParsedSkillMd {
            frontmatter: Frontmatter::default(),
            body: text.to_owned(),
            body_line: 1,
            notes,
        };
    }
    let mut offset = opening.len();
    let mut line_no = 1;
    let mut closed = None;
    for line in lines {
        line_no += 1;
        // Claude Code and the Agent Skills standard describe front matter between `---`
        // lines; a YAML end marker `...` is left to the YAML parser.
        if line.trim_end() == "---" {
            closed = Some((offset, offset + line.len(), line_no + 1));
            break;
        }
        offset += line.len();
    }
    let Some((yaml_stop, body_start, body_line)) = closed else {
        notes.push(ParseNote::UnclosedFrontmatter);
        return ParsedSkillMd {
            frontmatter: Frontmatter::default(),
            body: text.to_owned(),
            body_line: 1,
            notes,
        };
    };
    let yaml = &text[opening.len()..yaml_stop];
    let body = text[body_start..].to_owned();
    let frontmatter = if yaml.len() > MAX_FRONTMATTER_BYTES {
        notes.push(ParseNote::FrontmatterTooLarge);
        Frontmatter::default()
    } else {
        parse_frontmatter(yaml, &mut notes)
    };
    ParsedSkillMd {
        frontmatter,
        body,
        body_line,
        notes,
    }
}

fn parse_frontmatter(yaml: &str, notes: &mut Vec<ParseNote>) -> Frontmatter {
    if yaml.trim().is_empty() {
        return Frontmatter::default();
    }
    let value: Value = match serde_saphyr::from_str(yaml) {
        Ok(v) => v,
        Err(e) => {
            let message: String = e.to_string().chars().take(300).collect();
            notes.push(ParseNote::InvalidYaml { message });
            return Frontmatter::default();
        }
    };
    let map = match value {
        Value::Object(m) => m,
        Value::Null => return Frontmatter::default(),
        _ => {
            notes.push(ParseNote::FrontmatterNotMapping);
            return Frontmatter::default();
        }
    };
    let mut fields = Fields { map, notes };
    let fm = Frontmatter {
        name: fields.string("name"),
        description: fields.string("description"),
        when_to_use: fields.string("when_to_use"),
        disable_model_invocation: fields.boolean("disable-model-invocation"),
        user_invocable: fields.boolean("user-invocable"),
        allowed_tools: fields.list("allowed-tools"),
        disallowed_tools: fields.list("disallowed-tools"),
        model: fields.string("model"),
        effort: fields.string("effort"),
        context: fields.string("context"),
        agent: fields.string("agent"),
        background: fields.boolean("background"),
        shell: fields.string("shell"),
        hooks: fields.raw("hooks"),
        paths: fields.list("paths"),
        license: fields.string("license"),
        compatibility: fields.string("compatibility"),
        metadata: fields.string_map("metadata"),
        extra: BTreeMap::new(),
    };
    Frontmatter {
        extra: fields.map.into_iter().collect(),
        ..fm
    }
}

struct Fields<'a> {
    map: Map<String, Value>,
    notes: &'a mut Vec<ParseNote>,
}

impl Fields<'_> {
    fn wrong(&mut self, field: &str, expected: &'static str) {
        self.notes.push(ParseNote::WrongType {
            field: field.to_owned(),
            expected,
        });
    }

    fn raw(&mut self, key: &str) -> Option<Value> {
        match self.map.shift_remove(key) {
            None | Some(Value::Null) => None,
            Some(v) => Some(v),
        }
    }

    fn string(&mut self, key: &str) -> Option<String> {
        match self.raw(key)? {
            Value::String(s) => Some(s),
            Value::Bool(b) => Some(b.to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => {
                self.wrong(key, "text");
                None
            }
        }
    }

    fn boolean(&mut self, key: &str) -> Option<bool> {
        match self.raw(key)? {
            Value::Bool(b) => Some(b),
            Value::String(s) if s.eq_ignore_ascii_case("true") => Some(true),
            Value::String(s) if s.eq_ignore_ascii_case("false") => Some(false),
            _ => {
                self.wrong(key, "true or false");
                None
            }
        }
    }

    fn list(&mut self, key: &str) -> Vec<String> {
        match self.raw(key) {
            None => Vec::new(),
            Some(Value::String(s)) => split_tool_list(&s),
            Some(Value::Array(items)) => {
                let mut out = Vec::new();
                for item in items {
                    match item {
                        Value::String(s) => out.push(s.trim().to_owned()),
                        Value::Number(n) => out.push(n.to_string()),
                        Value::Bool(b) => out.push(b.to_string()),
                        _ => self.wrong(key, "list of text"),
                    }
                }
                out.retain(|s| !s.is_empty());
                out
            }
            Some(_) => {
                self.wrong(key, "list of text");
                Vec::new()
            }
        }
    }

    fn string_map(&mut self, key: &str) -> BTreeMap<String, String> {
        match self.raw(key) {
            None => BTreeMap::new(),
            Some(Value::Object(m)) => m
                .into_iter()
                .map(|(k, v)| {
                    let v = match v {
                        Value::String(s) => s,
                        other => other.to_string(),
                    };
                    (k, v)
                })
                .collect(),
            Some(_) => {
                self.wrong(key, "mapping");
                BTreeMap::new()
            }
        }
    }
}

/// Splits `Bash(git add:*), Read Write` into tools: commas and spaces separate entries,
/// except inside parentheses.
pub fn split_tool_list(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for c in text.chars() {
        match c {
            '(' => {
                depth += 1;
                current.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            ',' | ' ' | '\t' | '\n' | '\r' if depth == 0 => {
                if !current.trim().is_empty() {
                    out.push(current.trim().to_owned());
                }
                current.clear();
            }
            _ => current.push(c),
        }
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_owned());
    }
    out
}
