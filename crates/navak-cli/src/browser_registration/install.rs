//! Register the bundled Chromium host in the current user's installation.

use std::fs;
use std::io::{ErrorKind, Write};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context as _, ensure};
#[cfg(test)]
use navak_browser_host::manifest::manifest_path;
use navak_browser_host::manifest::{Family, FirefoxManifest, HostManifest};
use navak_files::Root;
use navak_win::user_env::register_default_paths;

use navak_browser_host::installation::{check_manifest, local_file};

pub(crate) fn run(family: Family, json: bool) -> anyhow::Result<ExitCode> {
    let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is unset")?;
    let exe = std::env::current_exe()?;
    let entries = super::selected_keys(family);
    install_in(
        exe.parent().context("missing installation directory")?,
        Path::new(&local),
        &entries,
        family,
    )?;
    let mut out = std::io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(
            &mut out,
            &entries
                .iter()
                .map(|(name, _)| serde_json::json!({"browser": name, "status": "ready"}))
                .collect::<Vec<_>>(),
        )?;
        writeln!(out)?;
    } else {
        for (name, _) in entries {
            writeln!(out, "{name}  ready")?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn install_in(
    bin_dir: &Path,
    local: &Path,
    keys: &[(&str, String)],
    family: Family,
) -> anyhow::Result<()> {
    let bin = Root::pin_local_dir(bin_dir)?;
    let bin_dir = bin.launch_path()?;
    let host = bin_dir.join("navak-browser-host.exe");
    let host_file = local_file(&host)?;
    let engine_file = local_file(&bin_dir.join("navak-engine.exe"))?;
    host_file.check_plain()?;
    engine_file.check_plain()?;
    let _root = Root::pin_local_dir(local)?;
    let mut dir = local.to_owned();
    let mut held = Vec::new();
    for name in ["Navak", "browser"] {
        dir.push(name);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.into()),
        }
        // Pin each existing prefix before creating anything underneath it.
        held.push(Root::pin_local_dir(&dir)?);
    }
    let manifest = family.path(local);
    if !manifest.try_exists()? {
        let body = match family {
            Family::Chromium => HostManifest::for_exe(&host)?.to_json()?,
            Family::Firefox => serde_json::to_string_pretty(&FirefoxManifest::for_exe(&host)?)?,
        };
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        temp.write_all(body.as_bytes())?;
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(&manifest) {
            Ok(_) => {}
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.error.into()),
        }
    }
    let manifest_guard = local_file(&manifest)?;
    // Keep the verified bytes readable and unchanged through the registry commit.
    const FILE_SHARE_READ: u32 = 1;
    let _contents = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&manifest)
        .context("could not hold the browser manifest for registration")?;
    // The browser reopens the registered path for future connections. Compare the
    // installation location as well as holding the host through registration.
    let installed = check_manifest(&manifest, family)?;
    ensure!(
        fs::canonicalize(&installed)? == fs::canonicalize(&host)?,
        "existing manifest points to another installation"
    );
    manifest_guard.check_plain()?;
    let paths: Vec<_> = keys.iter().map(|(_, key)| key.clone()).collect();
    register_default_paths(&paths, &super::registration_path(&manifest))
        .context("could not register browser hosts")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_win::user_env::{delete_user_key_tree, read_string_value, write_string_value};

    struct Scratch(String);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = delete_user_key_tree(&self.0);
        }
    }

    #[test]
    fn firefox_registers_separately_and_keeps_other_registrations() -> anyhow::Result<()> {
        use navak_browser_host::FIREFOX_EXTENSION_ID;
        use navak_browser_host::registry::Browser;
        let dir = tempfile::tempdir()?;
        let root = Scratch(format!(
            r"Software\NavakTest\FirefoxInstall-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ));
        let keys = [("Firefox", format!(r"{}\{}", root.0, Browser::Firefox.key()))];
        let chrome = format!(r"{}\{}", root.0, Browser::Chrome.key());
        write_string_value(&chrome, "", "unrelated", 1)?;
        for name in ["navak-engine.exe", "navak-browser-host.exe"] {
            fs::write(dir.path().join(name), b"presence fixture")?;
        }
        install_in(dir.path(), dir.path(), &keys, Family::Firefox)?;
        install_in(dir.path(), dir.path(), &keys, Family::Firefox)?;
        let path = Family::Firefox.path(dir.path());
        let original = fs::read(&path)?;
        let manifest: serde_json::Value = serde_json::from_slice(&original)?;
        assert_eq!(
            manifest["allowed_extensions"],
            serde_json::json!([FIREFOX_EXTENSION_ID])
        );
        assert!(manifest.get("allowed_origins").is_none());
        assert!(!Family::Chromium.path(dir.path()).exists());
        assert_eq!(
            read_string_value(&keys[0].1, "")?,
            Some((path.to_str().unwrap().into(), 1))
        );
        assert_eq!(
            super::super::unregister(keys.clone(), &path, true, Vec::new())?,
            ExitCode::SUCCESS
        );
        assert_eq!(read_string_value(&keys[0].1, "")?, None);
        assert_eq!(
            read_string_value(&chrome, "")?,
            Some(("unrelated".into(), 1))
        );
        assert_eq!(fs::read(&path)?, original);
        write_string_value(&keys[0].1, "", "unrelated", 2)?;
        assert!(install_in(dir.path(), dir.path(), &keys, Family::Firefox).is_err());
        assert_eq!(
            super::super::unregister(keys.clone(), &path, true, Vec::new())?,
            ExitCode::FAILURE
        );
        assert_eq!(
            read_string_value(&keys[0].1, "")?,
            Some(("unrelated".into(), 2))
        );
        Ok(())
    }

    #[test]
    fn install_repeats_and_leaves_foreign_files_and_registrations_intact() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = Scratch(format!(
            r"Software\NavakTest\BrowserInstall-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ));
        let keys = super::super::keys().map(|(name, key)| (name, format!(r"{}\{key}", root.0)));
        let chrome = &keys[0].1;
        let edge = &keys[1].1;
        let local = dir.path().join("local app data");
        fs::create_dir(&local)?;
        let path = manifest_path(&local);
        fs::write(
            dir.path().join("navak-browser-host.exe"),
            b"synthetic native host",
        )?;
        assert!(install_in(dir.path(), &local, &keys, Family::Chromium).is_err());
        assert!(!path.exists());
        fs::write(dir.path().join("navak-engine.exe"), b"synthetic engine")?;
        write_string_value(edge, "", "other", 1)?;
        assert!(install_in(dir.path(), &local, &keys, Family::Chromium).is_err());
        assert_eq!(read_string_value(chrome, "")?, None);
        assert_eq!(read_string_value(edge, "")?, Some(("other".into(), 1)));
        delete_user_key_tree(edge)?;
        for _ in 0..2 {
            install_in(dir.path(), &local, &keys, Family::Chromium)?;
            for (_, key) in &keys {
                assert_eq!(
                    read_string_value(key, "")?,
                    Some((path.to_str().unwrap().into(), 1))
                );
            }
        }
        assert_eq!(
            super::super::unregister(keys.clone(), &path, true, Vec::new())?,
            ExitCode::SUCCESS
        );
        let writer = fs::File::options().write(true).open(&path)?;
        assert!(install_in(dir.path(), &local, &keys, Family::Chromium).is_err());
        assert_eq!(read_string_value(chrome, "")?, None);
        assert_eq!(read_string_value(edge, "")?, None);
        drop(writer);
        install_in(dir.path(), &local, &keys, Family::Chromium)?;
        assert_eq!(
            super::super::unregister(keys.clone(), &path, true, Vec::new())?,
            ExitCode::SUCCESS
        );
        fs::write(&path, b"foreign file")?;
        assert!(install_in(dir.path(), &local, &keys, Family::Chromium).is_err());
        assert_eq!(fs::read(&path)?, b"foreign file");
        assert_eq!(read_string_value(chrome, "")?, None);
        Ok(())
    }

    #[test]
    fn either_local_appdata_spelling_registers_and_removes_the_same_path() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = Scratch(format!(
            r"Software\NavakTest\InstallPaths-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ));
        let keys = super::super::keys().map(|(name, key)| (name, format!(r"{}\{key}", root.0)));
        for exe in ["navak-engine.exe", "navak-browser-host.exe"] {
            fs::write(dir.path().join(exe), b"file presence fixture")?;
        }
        let local = dir.path().join("Local данных");
        fs::create_dir(&local)?;
        let extended = fs::canonicalize(&local)?;
        let expected = manifest_path(&local);
        for (first, second) in [(&extended, &local), (&local, &extended)] {
            install_in(dir.path(), first, &keys, Family::Chromium)?;
            install_in(dir.path(), second, &keys, Family::Chromium)?;
            for (_, key) in &keys {
                assert_eq!(
                    read_string_value(key, "")?,
                    Some((expected.to_str().unwrap().into(), 1))
                );
            }
            assert_eq!(
                super::super::unregister(keys.clone(), &manifest_path(second), true, Vec::new())?,
                ExitCode::SUCCESS
            );
            for (_, key) in &keys {
                assert_eq!(read_string_value(key, "")?, None);
            }
            assert!(expected.is_file());
        }
        Ok(())
    }
}
