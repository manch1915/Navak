//! Where the open session works, for the quiet line under the field: the
//! computer, the project's folder and the Git branch checked out there.
//!
//! The branch is read from the repository's `HEAD` file in the background
//! ([`read_branch`] blocks); the folder's name is taken as it is.

use std::path::{Path, PathBuf};

/// How many folders up from the session's folder a repository is looked
/// for.
const MAX_DEPTH: usize = 32;
/// The largest `HEAD` (or `.git` pointer) file read; a real one is a line.
const MAX_HEAD_BYTES: u64 = 4096;
/// Characters of a detached commit shown.
const SHORT_HASH: usize = 7;

/// The branch named by the contents of a `HEAD` file: the branch for
/// `ref: refs/heads/<name>`, a short hash for a detached head, `None` for
/// anything else.
pub fn branch_of_head(head: &str) -> Option<String> {
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        let name = reference
            .strip_prefix("refs/heads/")
            .unwrap_or(reference)
            .trim();
        return (!name.is_empty()).then(|| name.to_owned());
    }
    let hex = head.len() >= SHORT_HASH && head.chars().all(|c| c.is_ascii_hexdigit());
    hex.then(|| head[..SHORT_HASH].to_owned())
}

/// The folder a `.git` file points to (`gitdir: <path>`, a worktree or a
/// submodule), relative paths taken from `base`.
pub fn git_dir_of_pointer(pointer: &str, base: &Path) -> Option<PathBuf> {
    let path = pointer.trim().strip_prefix("gitdir:")?.trim();
    if path.is_empty() {
        return None;
    }
    let path = PathBuf::from(path);
    Some(if path.is_absolute() {
        path
    } else {
        base.join(path)
    })
}

fn read_small(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    file.take(MAX_HEAD_BYTES).read_to_string(&mut text).ok()?;
    Some(text)
}

/// The branch checked out in the repository holding `folder`, if any.
/// Blocks: call it off the window's thread.
pub fn read_branch(folder: &Path) -> Option<String> {
    for dir in folder.ancestors().take(MAX_DEPTH) {
        let git = dir.join(".git");
        let Ok(meta) = std::fs::metadata(&git) else {
            continue;
        };
        let git_dir = if meta.is_dir() {
            git
        } else {
            git_dir_of_pointer(&read_small(&git)?, dir)?
        };
        return branch_of_head(&read_small(&git_dir.join("HEAD"))?);
    }
    None
}

/// The last part of a folder's path, as the line names the project.
pub fn folder_name(folder: &Path) -> Option<String> {
    folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_is_read_from_its_reference_and_a_detached_head_as_a_short_hash() {
        assert_eq!(
            branch_of_head("ref: refs/heads/fix/retry-backoff\n").as_deref(),
            Some("fix/retry-backoff")
        );
        assert_eq!(
            branch_of_head("4f2a9c1e0b7d3a5f6e8c9d0a1b2c3d4e5f6a7b8c").as_deref(),
            Some("4f2a9c1")
        );
        assert_eq!(branch_of_head(""), None);
        assert_eq!(branch_of_head("ref: "), None);
        assert_eq!(branch_of_head("not a head"), None);
    }

    #[test]
    fn a_worktree_s_pointer_is_followed_from_its_own_folder() {
        let base = Path::new("C:/work/app");
        assert_eq!(
            git_dir_of_pointer("gitdir: ../repo/.git/worktrees/app\n", base),
            Some(base.join("../repo/.git/worktrees/app"))
        );
        assert_eq!(git_dir_of_pointer("nothing", base), None);
    }

    #[test]
    fn the_branch_is_found_from_a_folder_inside_the_repository() {
        let root = std::env::temp_dir().join(format!("navak-place-{}", std::process::id()));
        let inner = root.join("crates").join("app");
        std::fs::create_dir_all(&inner).expect("folders");
        std::fs::create_dir_all(root.join(".git")).expect(".git");
        std::fs::write(root.join(".git").join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        assert_eq!(read_branch(&inner).as_deref(), Some("main"));
        assert_eq!(
            folder_name(&root.join("orbita-api")).as_deref(),
            Some("orbita-api")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
