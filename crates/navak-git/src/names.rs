//! Validation of names and relative paths that come from outside the crate.
//!
//! Task ids, slugs, base revisions and the lists of files to copy and directories to link
//! reach this crate from settings and from the window. Each is checked before anything runs:
//! no way out of the directory (`..`, absolute paths, drive letters, alternate data
//! streams), no Windows device names, no names git would read as an option, no control
//! characters such as a line break. The allowed alphabets are small on purpose.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::Error;

/// Prefix of every branch this crate creates.
pub const BRANCH_PREFIX: &str = "navak/";
/// Longest task id.
pub const MAX_ID_LEN: usize = 40;
/// Longest slug.
pub const MAX_SLUG_LEN: usize = 40;
/// Longest relative path in the copy and link lists, in characters.
pub const MAX_REL_PATH_LEN: usize = 200;
/// Longest base revision accepted.
const MAX_BASE_LEN: usize = 256;

/// Checks a task id: 1 to [`MAX_ID_LEN`] of `a-z`, `0-9`, `_`, `-`, not starting with `-`.
///
/// Lower case only, because branch names are files under `.git\refs` and NTFS does not tell
/// `A` from `a`: two ids differing in case would share one branch.
pub fn check_id(id: &str) -> Result<(), Error> {
    check_word(id, "id", MAX_ID_LEN, |c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
    })
}

/// Checks a slug: 1 to [`MAX_SLUG_LEN`] of `a-z`, `0-9`, `-`, not starting or ending with `-`.
pub fn check_slug(slug: &str) -> Result<(), Error> {
    check_word(slug, "slug", MAX_SLUG_LEN, |c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
    })?;
    if slug.ends_with('-') {
        return Err(Error::invalid("slug", "ends with '-'"));
    }
    Ok(())
}

fn check_word(
    text: &str,
    what: &'static str,
    max: usize,
    allowed: impl Fn(char) -> bool,
) -> Result<(), Error> {
    if text.is_empty() {
        return Err(Error::invalid(what, "empty"));
    }
    if text.len() > max {
        return Err(Error::invalid(what, "too long"));
    }
    if text.starts_with('-') {
        return Err(Error::invalid(what, "starts with '-'"));
    }
    if !text.chars().all(allowed) {
        return Err(Error::invalid(
            what,
            "has a character outside the allowed set",
        ));
    }
    Ok(())
}

/// The branch for a task: `navak/<id>-<slug>`, after checking both parts.
pub fn branch_name(id: &str, slug: &str) -> Result<String, Error> {
    check_id(id)?;
    check_slug(slug)?;
    Ok(format!("{BRANCH_PREFIX}{id}-{slug}"))
}

/// Whether `branch` is a name [`branch_name`] could have produced.
pub(crate) fn is_our_branch(branch: &str) -> bool {
    let Some(rest) = branch.strip_prefix(BRANCH_PREFIX) else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= MAX_ID_LEN + 1 + MAX_SLUG_LEN
        && !rest.starts_with('-')
        && !rest.ends_with('-')
        && rest
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// A slug made from free text such as a task title: lower-case ASCII letters and digits,
/// everything else becomes one `-`, cut to [`MAX_SLUG_LEN`]. Text with no ASCII letters or
/// digits (for example a Russian title) gives `"task"`. The result always passes
/// [`check_slug`].
pub fn slugify(text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            if slug.len() == MAX_SLUG_LEN {
                break;
            }
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            if slug.len() + 1 >= MAX_SLUG_LEN {
                break;
            }
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        slug.push_str("task");
    }
    slug
}

/// Checks a base revision given by a caller: no option look-alike, no whitespace or control
/// characters, no `:` path syntax, bounded length. Git resolves it afterwards.
pub(crate) fn check_base(base: &str) -> Result<(), Error> {
    if base.is_empty() {
        return Err(Error::invalid("base", "empty"));
    }
    if base.len() > MAX_BASE_LEN {
        return Err(Error::invalid("base", "too long"));
    }
    if base.starts_with('-') {
        return Err(Error::invalid("base", "starts with '-'"));
    }
    if base
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == ':')
    {
        return Err(Error::invalid("base", "has a forbidden character"));
    }
    Ok(())
}

/// Longest branch name accepted.
pub const MAX_BRANCH_LEN: usize = 200;
/// Longest repository path accepted from outside, in bytes.
const MAX_REPO_PATH_LEN: usize = 4096;

/// Checks a branch name given by a caller against git's rules for references, plus: not
/// starting with `-`, no whitespace or control characters, at most [`MAX_BRANCH_LEN`] bytes.
pub fn check_branch(name: &str) -> Result<(), Error> {
    let bad = |reason| Err(Error::invalid("branch", reason));
    if name.is_empty() {
        return bad("empty");
    }
    if name.len() > MAX_BRANCH_LEN {
        return bad("too long");
    }
    if name.starts_with('-') {
        return bad("starts with '-'");
    }
    if name == "@" || name == "HEAD" {
        return bad("reserved name");
    }
    if name.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return bad("has a forbidden character");
    }
    if name.contains("..") || name.contains("@{") {
        return bad("has '..' or '@{'");
    }
    if name.ends_with('.') {
        return bad("ends with '.'");
    }
    for part in name.split('/') {
        if part.is_empty() {
            return bad("empty part");
        }
        if part.starts_with('.') || part.ends_with(".lock") {
            return bad("a part starts with '.' or ends with '.lock'");
        }
    }
    Ok(())
}

/// Checks a `/`-separated path of a file in a repository before it is handed to git or
/// opened: not empty or absolute, no `.`/`..` or `.git` part, no drive letter or stream
/// (`:`), no control characters such as a line break, not starting with `-`.
///
/// Looser than [`RelPath`]: it has to accept every name git can track on Windows.
pub(crate) fn check_repo_path(path: &str) -> Result<(), Error> {
    let bad = |reason| Err(Error::invalid("path", reason));
    if path.is_empty() {
        return bad("empty");
    }
    if path.len() > MAX_REPO_PATH_LEN {
        return bad("too long");
    }
    if path.starts_with('-') {
        return bad("starts with '-'");
    }
    if path
        .chars()
        .any(|c| c.is_control() || c == ':' || c == '\\')
    {
        return bad("has a forbidden character");
    }
    for part in path.split('/') {
        if part.is_empty() {
            return bad("empty part, absolute path or doubled separator");
        }
        if part == "." || part == ".." {
            return bad("'.' or '..' part");
        }
        if part.eq_ignore_ascii_case(".git") {
            return bad("points into .git");
        }
    }
    Ok(())
}

/// A relative path inside a repository, checked to stay inside it.
///
/// Parts are separated by `/` or `\`. Each part is a plain name: not empty, not `.` or `..`,
/// not `.git`, no `< > : " | ? *` and no control characters (so no drive letter, stream name
/// or line break), no trailing dot or space, and not a Windows device name such as `CON`,
/// `NUL` or `COM1` (with or without an extension).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RelPath {
    parts: Vec<String>,
}

impl RelPath {
    /// Parses and checks `text`.
    pub fn parse(text: &str) -> Result<Self, Error> {
        if text.is_empty() {
            return Err(Error::invalid("path", "empty"));
        }
        if text.chars().count() > MAX_REL_PATH_LEN {
            return Err(Error::invalid("path", "too long"));
        }
        let mut parts = Vec::new();
        for part in text.split(['/', '\\']) {
            check_part(part)?;
            parts.push(part.to_owned());
        }
        Ok(Self { parts })
    }

    /// The path below `base`.
    pub fn under(&self, base: &Path) -> PathBuf {
        let mut path = base.to_path_buf();
        for part in &self.parts {
            path.push(part);
        }
        path
    }

    /// The path with `/` separators, as git prints it.
    pub fn as_git(&self) -> String {
        self.parts.join("/")
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_git())
    }
}

impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RelPath({})", self.as_git())
    }
}

fn check_part(part: &str) -> Result<(), Error> {
    if part.is_empty() {
        return Err(Error::invalid(
            "path",
            "empty part, absolute path or doubled separator",
        ));
    }
    if part == "." || part == ".." {
        return Err(Error::invalid("path", "'.' or '..' part"));
    }
    if part.eq_ignore_ascii_case(".git") {
        return Err(Error::invalid("path", "points into .git"));
    }
    if part
        .chars()
        .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return Err(Error::invalid("path", "has a forbidden character"));
    }
    if part.ends_with('.') || part.ends_with(' ') {
        return Err(Error::invalid("path", "ends with a dot or a space"));
    }
    if is_device_name(part) {
        return Err(Error::invalid("path", "is a Windows device name"));
    }
    Ok(())
}

/// Whether `part` names a DOS device, which Windows opens instead of a file whatever the
/// directory and extension (`nul.txt` is `NUL`).
pub(crate) fn is_device_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix) {
            // COM1-COM9, LPT1-LPT9 and the superscript digits Windows also accepts.
            let mut chars = rest.chars();
            if let (Some(c), None) = (chars.next(), chars.next())
                && matches!(c, '1'..='9' | '¹' | '²' | '³')
            {
                return true;
            }
        }
    }
    false
}

/// Turns the last component of a repository directory into a safe directory name for the
/// worktree: characters outside `A-Z a-z 0-9 . _ -` become `_`, at most 32 characters, no
/// trailing dot, never a device name, never empty.
pub(crate) fn repo_dir_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    while out.ends_with('.') {
        out.pop();
    }
    if out.is_empty() || out.starts_with('.') || out.starts_with('-') || is_device_name(&out) {
        out.insert(0, 'r');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_slugs_should_accept_the_plain_alphabet() {
        assert!(check_id("a1b2").is_ok());
        assert!(check_id("task_7-x").is_ok());
        assert!(check_slug("fix-login-form").is_ok());
        assert_eq!(
            branch_name("s42", "fix-login").ok().as_deref(),
            Some("navak/s42-fix-login")
        );
    }

    #[test]
    fn ids_and_slugs_should_refuse_what_git_or_windows_would_misread() {
        for bad in [
            "",
            "-x",
            "A1",
            "a/b",
            "a..b",
            "a\nb",
            "a b",
            "a:b",
            "ü",
            "a\\b",
            &"a".repeat(41),
        ] {
            assert!(check_id(bad).is_err(), "id {bad:?}");
        }
        for bad in ["", "-x", "x-", "x_y", "x.lock", "x\r", "Fix"] {
            assert!(check_slug(bad).is_err(), "slug {bad:?}");
        }
    }

    #[test]
    fn slugify_should_always_give_a_valid_slug() {
        assert_eq!(slugify("Fix the Login form!"), "fix-the-login-form");
        assert_eq!(slugify("Починить вход"), "task");
        assert_eq!(slugify("--x--"), "x");
        assert_eq!(slugify(""), "task");
        let long = slugify(&"ab ".repeat(40));
        assert!(long.len() <= MAX_SLUG_LEN);
        for text in ["Fix the Login form!", "a", &"ab-".repeat(30), "a b c ---"] {
            assert!(check_slug(&slugify(text)).is_ok(), "{text:?}");
        }
    }

    #[test]
    fn relative_paths_should_stay_inside_the_repository() {
        assert!(RelPath::parse(".env").is_ok());
        assert!(RelPath::parse("web/node_modules").is_ok());
        assert!(RelPath::parse(r"web\node_modules").is_ok());
        for bad in [
            "",
            "..",
            "../x",
            "a/../../x",
            "/abs",
            r"\abs",
            r"C:\x",
            "C:x",
            r"\\server\share",
            r"\\?\C:\x",
            "a//b",
            "a/",
            ".git/config",
            ".GIT",
            "file.txt:stream",
            "nul",
            "NUL.txt",
            "com1",
            "lpt9.log",
            "COM¹",
            "x.",
            "x ",
            "a\nb",
            "a*b",
            "a?b",
            "a|b",
        ] {
            assert!(RelPath::parse(bad).is_err(), "{bad:?}");
        }
        assert!(RelPath::parse(&"a".repeat(201)).is_err());
    }

    #[test]
    fn branch_names_should_follow_git_rules() {
        for good in ["main", "feat/login", "navak/s1-fix", "v1.2", "фича"] {
            assert!(check_branch(good).is_ok(), "{good:?}");
        }
        for bad in [
            "", "-x", "@", "HEAD", "a b", "a\nb", "a..b", "a@{1}", "a~1", "a^", "a:b", "a?", "a*",
            "a[", r"a\b", "x.", "/x", "x/", "a//b", ".x", "a/.x", "x.lock", "a/b.lock",
        ] {
            assert!(check_branch(bad).is_err(), "{bad:?}");
        }
        assert!(check_branch(&"a".repeat(MAX_BRANCH_LEN + 1)).is_err());
    }

    #[test]
    fn repository_paths_should_stay_inside_and_not_look_like_options() {
        for good in [
            "a.txt",
            "мой файл.txt",
            "dir/sub dir/x",
            "dir/-x",
            ".env",
            "nul.txt",
        ] {
            assert!(check_repo_path(good).is_ok(), "{good:?}");
        }
        for bad in [
            "",
            "-x",
            "/abs",
            "a/../b",
            "..",
            "./a",
            "a//b",
            "a/",
            ".git/config",
            "a/.GIT/x",
            "C:/x",
            "a:stream",
            "a\nb",
            r"a\b",
        ] {
            assert!(check_repo_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn device_names_should_be_found_with_any_extension() {
        assert!(is_device_name("con"));
        assert!(is_device_name("Aux.json"));
        assert!(is_device_name("CONOUT$"));
        assert!(!is_device_name("console"));
        assert!(!is_device_name("com10"));
        assert!(!is_device_name("lpt"));
    }

    #[test]
    fn our_branches_should_be_recognised_and_others_not() {
        assert!(is_our_branch("navak/s1-fix"));
        assert!(!is_our_branch("main"));
        assert!(!is_our_branch("navak/"));
        assert!(!is_our_branch("navak/-x"));
        assert!(!is_our_branch("navak/a/b"));
    }

    #[test]
    fn repo_directory_names_should_be_safe() {
        assert_eq!(repo_dir_name("navak"), "navak");
        assert_eq!(repo_dir_name("мой проект"), "__________");
        assert_eq!(repo_dir_name("con"), "rcon");
        assert_eq!(repo_dir_name("..."), "r");
        assert_eq!(repo_dir_name(".hidden"), "r.hidden");
        assert_eq!(repo_dir_name(&"x".repeat(50)).len(), 32);
    }
}
