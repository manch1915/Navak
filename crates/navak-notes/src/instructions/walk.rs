//! Walking folders for instruction files, and matching `claudeMdExcludes` patterns.

use std::fs;
use std::path::{Path, PathBuf};

/// Folders never looked into for files loaded on demand: tool output and dependencies.
const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    "__pycache__",
];

/// Limits for [`markdown_files`].
pub(crate) struct WalkLimits {
    /// Files returned at most.
    pub(crate) max_files: usize,
    /// Folder levels below the starting folder.
    pub(crate) max_depth: usize,
    /// Folders entered below the starting folder.
    pub(crate) max_dirs: usize,
}

/// `*.md` files under `dir`, breadth first with folders in name order, within the
/// limits; sorted by path. Links are not followed.
pub(crate) fn markdown_files(dir: &Path, limits: &WalkLimits) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut level = vec![dir.to_owned()];
    let mut entered = 0;
    'walk: for depth in 0..=limits.max_depth {
        let mut next = Vec::new();
        for current in &level {
            let Ok(entries) = fs::read_dir(current) else {
                continue;
            };
            let mut children = Vec::new();
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    children.push(path);
                } else if kind.is_file() && has_md_extension(&path) {
                    out.push(path);
                    if out.len() >= limits.max_files {
                        break 'walk;
                    }
                }
            }
            if depth < limits.max_depth {
                children.sort();
                for child in children {
                    if entered >= limits.max_dirs {
                        break;
                    }
                    entered += 1;
                    next.push(child);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    out.sort();
    out
}

/// Whether the path ends in `.md` (any case).
pub(crate) fn has_md_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
}

/// Folders below `root` (not `root` itself), breadth first and sorted within a level, up to
/// `max_dirs` folders and `max_depth` levels. Hidden folders, tool output and links are
/// skipped.
pub(crate) fn subfolders(root: &Path, max_dirs: usize, max_depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut level = vec![root.to_owned()];
    for _ in 0..max_depth {
        let mut next = Vec::new();
        for dir in &level {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            let mut children: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .filter(|e| {
                    let name = e.file_name();
                    let name = name.to_string_lossy();
                    !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_ref())
                })
                .map(|e| e.path())
                .collect();
            children.sort();
            for child in children {
                if out.len() >= max_dirs {
                    return out;
                }
                out.push(child.clone());
                next.push(child);
            }
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    out
}

/// Whether `path` matches a `claudeMdExcludes` pattern: `**` any number of folders, `*`
/// anything within one name, `?` one character; `/` and `\` are the same; letter case is
/// ignored, as on Windows.
pub(crate) fn excluded(path: &Path, patterns: &[String]) -> bool {
    let target = normalize(&path.to_string_lossy());
    let names: Vec<Vec<char>> = target.split('/').map(|n| n.chars().collect()).collect();
    patterns.iter().any(|p| {
        let normalized = normalize(p);
        let parts: Vec<Vec<char>> = normalized.split('/').map(|n| n.chars().collect()).collect();
        path_match(&parts, &names)
    })
}

fn normalize(s: &str) -> String {
    s.replace('\\', "/").to_lowercase()
}

/// Matches path names against pattern parts; a `**` part stands for any number of names.
/// Two pointers with one point to return to, so the time is at most the product of the
/// two lengths.
fn path_match(parts: &[Vec<char>], names: &[Vec<char>]) -> bool {
    let is_globstar = |p: &Vec<char>| p.len() == 2 && p[0] == '*' && p[1] == '*';
    let (mut p, mut n) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while n < names.len() {
        if p < parts.len() && is_globstar(&parts[p]) {
            back = Some((p, n));
            p += 1;
        } else if p < parts.len() && name_match(&parts[p], &names[n]) {
            p += 1;
            n += 1;
        } else if let Some((bp, bn)) = back {
            // Let the last `**` take one more name and try again from there.
            p = bp + 1;
            n = bn + 1;
            back = Some((bp, bn + 1));
        } else {
            return false;
        }
    }
    parts[p..].iter().all(is_globstar)
}

/// Matches one name: `*` any run of characters, `?` one character. Same two-pointer scheme.
fn name_match(pattern: &[char], name: &[char]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && pattern[p] == '*' {
            back = Some((p, n));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if let Some((bp, bn)) = back {
            p = bp + 1;
            n = bn + 1;
            back = Some((bp, bn + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclude_patterns_match_like_globs() {
        let path = Path::new("C:\\Work\\repo\\vendor\\lib\\CLAUDE.md");
        assert!(excluded(path, &["**/vendor/**".into()]));
        assert!(excluded(path, &["c:/work/repo/*/lib/CLAUDE.md".into()]));
        assert!(excluded(path, &["**/CLAUDE.?d".into()]));
        assert!(!excluded(path, &["**/other/**".into()]));
        assert!(!excluded(path, &["C:/Work/*/CLAUDE.md".into()]));
    }

    #[test]
    fn n6_glob_matching_is_not_exponential() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let name = format!("c:/{}", "a".repeat(200));
            let stars = format!("c:/{}b", "*a".repeat(30));
            let deep = format!("c:/{}x", "a/".repeat(200));
            let globstars = format!("c:/{}y", "**/".repeat(30));
            let r = (
                excluded(Path::new(&name), &[stars]),
                excluded(Path::new(&deep), &[globstars]),
            );
            let _ = tx.send(r);
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(2));
        assert_eq!(
            got.ok(),
            Some((false, false)),
            "matching took longer than 2 s"
        );
    }
}
