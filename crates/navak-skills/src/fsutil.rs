//! Walking a skill folder without following links out of it.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::skill::{EntryKind, ParseNote};

/// What to do with a symbolic link or junction met during a walk.
#[derive(Debug, Clone)]
pub(crate) enum Links {
    /// List it as [`EntryKind::Symlink`] and do not look behind it.
    Record,
    /// Treat it as what it points to when that is inside `root` (already canonical) and not
    /// inside a `.git` folder; leave it out otherwise.
    FollowWithin(PathBuf),
    /// Fail the walk.
    Refuse,
}

/// One file (or link, or other entry) found by [`walk`].
#[derive(Debug, Clone)]
pub(crate) struct WalkEntry {
    /// Path relative to the walked folder, `/`-separated.
    pub(crate) rel: String,
    /// Full path on disk.
    pub(crate) path: PathBuf,
    pub(crate) kind: EntryKind,
    pub(crate) size: u64,
}

pub(crate) struct WalkOptions<'a> {
    pub(crate) max_depth: usize,
    pub(crate) max_entries: usize,
    pub(crate) links: Links,
    /// Folder names not to enter.
    pub(crate) skip_dirs: &'a [&'a str],
}

/// Lists every file under `root`, sorted by relative path bytes. Problems below the top
/// folder become notes; only an unreadable `root` or a refused link is an error.
pub(crate) fn walk(
    root: &Path,
    opts: &WalkOptions<'_>,
) -> Result<(Vec<WalkEntry>, Vec<ParseNote>)> {
    let mut entries = Vec::new();
    let mut notes = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.to_path_buf(), String::new(), 0)];
    let mut first = true;
    'dirs: while let Some((dir, prefix, depth)) = stack.pop() {
        let reader = match std::fs::read_dir(&dir) {
            Ok(r) => r,
            Err(e) if first => return Err(Error::io(&dir, e)),
            Err(_) => {
                notes.push(ParseNote::Unreadable(prefix));
                continue;
            }
        };
        first = false;
        for item in reader {
            let Ok(item) = item else {
                notes.push(ParseNote::Unreadable(prefix.clone()));
                continue;
            };
            let name = item.file_name();
            let Some(name) = name.to_str() else {
                notes.push(ParseNote::BadFileName(format!(
                    "{prefix}{}",
                    name.to_string_lossy()
                )));
                continue;
            };
            let rel = format!("{prefix}{name}");
            let path = item.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                notes.push(ParseNote::Unreadable(rel));
                continue;
            };
            let ft = meta.file_type();
            let (is_dir, is_file, size) = if ft.is_symlink() {
                match &opts.links {
                    Links::Record => {
                        push(
                            &mut entries,
                            &mut notes,
                            opts,
                            rel,
                            path,
                            EntryKind::Symlink,
                            0,
                        );
                        if entries.len() >= opts.max_entries {
                            break 'dirs;
                        }
                        continue;
                    }
                    Links::Refuse => {
                        return Err(Error::UnsafePath {
                            path: rel,
                            reason: "link inside skill folder",
                        });
                    }
                    Links::FollowWithin(limit) => {
                        let Ok(target) = std::fs::canonicalize(&path) else {
                            continue;
                        };
                        if !target.starts_with(limit)
                            || target.components().any(|c| c.as_os_str() == ".git")
                        {
                            continue;
                        }
                        let Ok(tmeta) = std::fs::metadata(&target) else {
                            continue;
                        };
                        (tmeta.is_dir(), tmeta.is_file(), tmeta.len())
                    }
                }
            } else {
                (ft.is_dir(), ft.is_file(), meta.len())
            };
            if is_dir {
                if opts.skip_dirs.iter().any(|s| s.eq_ignore_ascii_case(name)) {
                    continue;
                }
                if depth + 1 >= opts.max_depth {
                    notes.push(ParseNote::TooDeep(rel));
                    continue;
                }
                stack.push((path, format!("{rel}/"), depth + 1));
            } else {
                let kind = if is_file {
                    EntryKind::File
                } else {
                    EntryKind::Other
                };
                push(&mut entries, &mut notes, opts, rel, path, kind, size);
                if entries.len() >= opts.max_entries {
                    break 'dirs;
                }
            }
        }
    }
    entries.sort_by(|a, b| a.rel.as_bytes().cmp(b.rel.as_bytes()));
    Ok((entries, notes))
}

fn push(
    entries: &mut Vec<WalkEntry>,
    notes: &mut Vec<ParseNote>,
    opts: &WalkOptions<'_>,
    rel: String,
    path: PathBuf,
    kind: EntryKind,
    size: u64,
) {
    entries.push(WalkEntry {
        rel,
        path,
        kind,
        size,
    });
    if entries.len() >= opts.max_entries {
        notes.push(ParseNote::TooManyFiles(opts.max_entries));
    }
}

/// Copies the files listed by a walk of `from` into `to`, which must not exist yet.
pub(crate) fn copy_tree(from_entries: &[WalkEntry], to: &Path) -> Result<()> {
    std::fs::create_dir(to).map_err(|e| Error::io(to, e))?;
    for entry in from_entries {
        if entry.kind != EntryKind::File {
            return Err(Error::UnsafePath {
                path: entry.rel.clone(),
                reason: "not a regular file",
            });
        }
        fail_point()?;
        let dest = crate::paths::join_checked(to, &entry.rel)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        std::fs::copy(&entry.path, &dest).map_err(|e| Error::io(&dest, e))?;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Copies left before [`copy_tree`] fails, to test an interrupted install.
    pub(crate) static FAIL_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn fail_point() -> Result<()> {
    FAIL_AFTER.with(|f| match f.get() {
        Some(0) => Err(Error::io(
            "fail-point",
            std::io::Error::other("injected failure"),
        )),
        Some(n) => {
            f.set(Some(n - 1));
            Ok(())
        }
        None => Ok(()),
    })
}

#[cfg(not(test))]
fn fail_point() -> Result<()> {
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Renames left before [`rename`] starts failing, to test a failed swap.
    pub(crate) static FAIL_RENAMES_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// `std::fs::rename`, with a failure that tests can inject.
pub(crate) fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    {
        let fail = FAIL_RENAMES_AFTER.with(|f| match f.get() {
            Some(0) => true,
            Some(n) => {
                f.set(Some(n - 1));
                false
            }
            None => false,
        });
        if fail {
            return Err(std::io::Error::other("injected rename failure"));
        }
    }
    std::fs::rename(from, to)
}
