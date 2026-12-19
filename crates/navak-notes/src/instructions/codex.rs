//! Which instruction files Codex loads.

use std::path::{Path, PathBuf};

use super::{FileState, Load, Origin, Request, RulesFile, chain, file_size};

const OVERRIDE: &str = "AGENTS.override.md";
const AGENTS: &str = "AGENTS.md";

/// Bytes read to tell whether a file holds anything but white space.
const EMPTY_PROBE: u64 = 64 * 1024;

/// Whether the file is empty or white space only (as far as its first 64 KiB show).
fn is_blank(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(file) = std::fs::File::open(path) else {
        return true;
    };
    let mut bytes = Vec::new();
    if file.take(EMPTY_PROBE).read_to_end(&mut bytes).is_err() {
        return true;
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    bytes.iter().all(u8::is_ascii_whitespace)
}

/// The candidates of one folder in Codex's order: the first non-blank one is read, the
/// others are listed as shadowed or empty. Returns whether one was read.
fn pick(list: &mut Vec<RulesFile>, dir: &Path, names: &[String], origin: Origin) -> bool {
    let mut chosen = false;
    for name in names {
        let path = dir.join(name);
        let Some(size) = file_size(&path) else {
            continue;
        };
        let state = if chosen {
            FileState::ShadowedInFolder
        } else if is_blank(&path) {
            FileState::Empty
        } else {
            chosen = true;
            FileState::Read
        };
        list.push(RulesFile {
            path,
            origin,
            load: Load::Startup,
            state,
            size: Some(size),
        });
    }
    chosen
}

fn absent(list: &mut Vec<RulesFile>, path: PathBuf, origin: Origin) {
    list.push(RulesFile {
        path,
        origin,
        load: Load::Startup,
        state: FileState::Absent,
        size: None,
    });
}

pub(super) fn resolve(request: &Request) -> Vec<RulesFile> {
    let mut list = Vec::new();
    if let Some(home) = &request.agent_home {
        let names = [OVERRIDE.to_owned(), AGENTS.to_owned()];
        if !pick(&mut list, home, &names, Origin::CodexHome)
            && !list.iter().any(|f| f.path == home.join(AGENTS))
        {
            absent(&mut list, home.join(AGENTS), Origin::CodexHome);
        }
    }

    let mut names = vec![OVERRIDE.to_owned(), AGENTS.to_owned()];
    names.extend(
        request
            .codex
            .fallback_filenames
            .iter()
            .filter(|n| !n.is_empty() && !n.contains(['/', '\\']))
            .cloned(),
    );
    let dirs = match &request.project_root {
        Some(root) => chain(root, &request.cwd),
        None => vec![request.cwd.clone()],
    };
    for dir in &dirs {
        let read = pick(&mut list, dir, &names, Origin::CodexProject);
        if !read && *dir == request.cwd && !list.iter().any(|f| f.path == dir.join(AGENTS)) {
            absent(&mut list, dir.join(AGENTS), Origin::CodexProject);
        }
    }
    list
}
