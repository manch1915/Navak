//! Exercise the shipped CLI parser, sibling lookup and LaunchAgent plist in an isolated HOME.
#![cfg(target_os = "macos")]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use navak_win::spawn::command;

#[test]
fn login_item_uses_the_sibling_executable_and_next_aqua_login() -> anyhow::Result<()> {
    let temp = tempfile::tempdir_in("/private/tmp")?;
    let home = temp.path().canonicalize()?;
    let bin = home.join("App & Tools");
    fs::create_dir(&bin)?;
    let cli = bin.join("navak");
    fs::copy(env!("CARGO_BIN_EXE_navak"), &cli)?;
    let engine = bin.join("navak-engine");
    let run = |mode| {
        command(&cli)
            .env_clear()
            .env("HOME", &home)
            .args(["engine", "autostart", mode])
            .output()
    };
    assert!(!run("on")?.status.success());
    assert!(!home.join("Library").exists());
    fs::write(&engine, b"fixture, never executed")?;
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
    for mode in ["on", "on", "status"] {
        let out = run(mode)?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout, b"autostart on\n");
    }
    let plist = home.join("Library/LaunchAgents/org.navak.engine.plist");
    for (key, expected) in [
        ("ProgramArguments.0", engine.to_str().unwrap()),
        ("ProgramArguments.1", "--foreground"),
        ("LimitLoadToSessionType", "Aqua"),
        ("RunAtLoad", "true"),
    ] {
        let out = command("/usr/bin/plutil")
            .args(["-extract", key, "raw", "-o", "-"])
            .arg(&plist)
            .output()?;
        assert!(out.status.success());
        assert_eq!(std::str::from_utf8(&out.stdout)?.trim_end(), expected);
    }
    // Darwin sun_path has 104 bytes including the terminating NUL.
    let socket = navak_ipc::unix_socket_path(&navak_core::paths::Paths::macos_profile(&home));
    let padding = 103 - socket.as_os_str().len() - 1;
    for (extra, fits) in [(0, true), (1, false)] {
        let alternate = home.join("x".repeat(padding + extra));
        fs::create_dir(&alternate)?;
        let out = command(&cli)
            .env_clear()
            .env("HOME", &alternate)
            .env("NAVAK_HOME", &home)
            .args(["engine", "autostart", "on"])
            .output()?;
        assert_eq!(
            out.status.success(),
            fits,
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            alternate
                .join("Library/LaunchAgents/org.navak.engine.plist")
                .exists(),
            fits
        );
        if !fits {
            assert!(String::from_utf8_lossy(&out.stderr).contains("socket path is too long"));
        }
    }
    fs::remove_file(engine)?;
    for mode in ["off", "off", "status"] {
        let out = run(mode)?;
        assert!(out.status.success());
        assert_eq!(out.stdout, b"autostart off\n");
    }
    assert!(!plist.exists());
    Ok(())
}
