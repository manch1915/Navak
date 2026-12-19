//! Real junctions in a temporary folder.

#![cfg(windows)]

use std::fs;

use navak_win::junction;

#[test]
fn a_junction_should_show_the_target_and_removing_it_should_keep_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("cache");
    fs::create_dir_all(target.join("pkg")).unwrap();
    fs::write(target.join("pkg").join("index.js"), b"module.exports = 1;").unwrap();
    let link = dir.path().join("node_modules");

    junction::create(&link, &target).unwrap();

    assert!(junction::is_link_dir(&link).unwrap());
    assert_eq!(
        fs::read(link.join("pkg").join("index.js")).unwrap(),
        b"module.exports = 1;"
    );

    junction::remove(&link).unwrap();

    assert!(!link.exists());
    assert_eq!(
        fs::read(target.join("pkg").join("index.js")).unwrap(),
        b"module.exports = 1;"
    );
}

#[test]
fn removing_a_real_directory_should_be_refused() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("keep.txt"), b"x").unwrap();

    assert!(junction::remove(&real).is_err());
    assert!(real.join("keep.txt").exists());
    assert!(!junction::is_link_dir(&real).unwrap());
}

#[test]
fn an_existing_link_path_should_be_refused_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();
    let link = dir.path().join("taken");
    fs::create_dir(&link).unwrap();
    fs::write(link.join("mine.txt"), b"x").unwrap();

    assert!(junction::create(&link, &target).is_err());
    assert!(link.join("mine.txt").exists());
}

#[test]
fn a_missing_target_should_leave_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link");

    assert!(junction::create(&link, &dir.path().join("absent")).is_err());
    assert!(!link.exists());
}
