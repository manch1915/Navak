//! 5.1: environment checks against the real git and file system.

use crate::common;

use common::Sandbox;
use navak_git::env::{self, MIN_GIT};

#[test]
fn the_installed_git_should_be_new_enough() {
    let sandbox = Sandbox::new();
    let version = env::git_version(&sandbox.git()).unwrap();
    assert!(version >= MIN_GIT);
    eprintln!("git {version}");
}

#[test]
fn long_paths_should_follow_the_repository_config() {
    let sandbox = Sandbox::new();
    let git = sandbox.git();
    // No global or system config: unset counts as off.
    assert!(!env::long_paths(&git, &sandbox.repo).unwrap());
    sandbox.git_in(&sandbox.repo, &["config", "core.longpaths", "true"]);
    assert!(env::long_paths(&git, &sandbox.repo).unwrap());
    sandbox.git_in(&sandbox.repo, &["config", "core.longpaths", "false"]);
    assert!(!env::long_paths(&git, &sandbox.repo).unwrap());
}

#[test]
fn a_junction_should_be_possible_without_administrator_rights() {
    let dir = tempfile::tempdir().unwrap();
    let links = env::probe_links(dir.path()).unwrap();
    eprintln!("{links:?}");
    assert!(links.junction.works(), "{:?}", links.junction);
    // Symbolic links depend on developer mode; whatever the answer, the probe cleans up.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn the_whole_check_should_report_everything() {
    let sandbox = Sandbox::new();
    let probe = sandbox.dir.path().join("probe");
    std::fs::create_dir(&probe).unwrap();
    let found = env::check_environment(&sandbox.git(), &sandbox.repo, &probe).unwrap();
    assert!(found.git >= MIN_GIT);
    assert!(!found.long_paths);
    assert!(found.links.junction.works());
}
