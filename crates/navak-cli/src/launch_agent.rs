//! Per-user LaunchAgent for the next Aqua login. Only explicit CLI commands edit it.
use rustix::fs::{
    AtFlags, FileType, Mode as FileMode, OFlags, Stat, fstat, mkdirat, open, openat, statat,
    unlinkat,
};
use rustix::io::Errno;
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::Path;

use anyhow::{Context as _, Result, bail, ensure};

#[derive(Clone, Copy)]
pub(super) enum Mode {
    On,
    Off,
    Status,
}

impl std::str::FromStr for Mode {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            "status" => Ok(Self::Status),
            _ => Err("expected on, off or status"),
        }
    }
}

const NAME: &str = "org.navak.engine.plist";
// Bind the marker to the installed inode so a copied plist is not adopted.
const OWNER_ATTR: &str = "user.org.navak.engine.autostart";
fn owner_marker(st: &Stat) -> String {
    format!("{}:{}", st.st_dev, st.st_ino)
}
const PREFIX: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<!-- Managed by navak engine autostart -->
<dict>
    <key>Label</key><string>org.navak.engine</string>
    <key>LimitLoadToSessionType</key><string>Aqua</string>
    <key>RunAtLoad</key><true/>
    <key>ProgramArguments</key>
    <array><string>"#;
const SUFFIX: &str = "</string><string>--foreground</string></array>\n</dict>\n</plist>\n";

fn plist(engine: &Path) -> Result<String> {
    ensure!(engine.is_absolute(), "engine path must be absolute");
    let path = engine.to_str().context("engine path must be UTF-8")?;
    ensure!(
        !path
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}')),
        "unsupported character in engine path"
    );
    let escaped = path
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Ok(format!("{PREFIX}{escaped}{SUFFIX}"))
}

// Stage beside the destination, through the locked directory descriptor. A crash
// can leave an unpublished .tmp file; exclusive creation skips any such name.
fn publish(dir: &File, bytes: &[u8]) -> Result<()> {
    use rustix::fs::{RenameFlags, renameat_with};
    let pid = std::process::id();
    for sequence in 0..128 {
        let name = format!(".{NAME}.{pid}.{sequence}.tmp");
        let flags = OFlags::WRONLY | OFlags::CLOEXEC | OFlags::CREATE | OFlags::EXCL;
        let mut file = match openat(dir, name.as_str(), flags, FileMode::RUSR | FileMode::WUSR) {
            Ok(fd) => File::from(fd),
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(e.into()),
        };
        let result = (|| -> Result<()> {
            file.write_all(bytes)?;
            rustix::fs::fsetxattr(
                &file,
                OWNER_ATTR,
                owner_marker(&fstat(&file)?).as_bytes(),
                rustix::fs::XattrFlags::CREATE,
            )?;
            file.sync_all()?;
            renameat_with(dir, name.as_str(), dir, NAME, RenameFlags::NOREPLACE)?;
            Ok(())
        })();
        if result.is_err() {
            unlinkat(dir, name.as_str(), AtFlags::empty())?;
        }
        return result;
    }
    bail!("could not reserve a temporary login entry")
}

fn trusted_directory(st: &Stat, uid: u32) -> Result<()> {
    ensure!(
        st.st_uid == uid && st.st_mode & 0o022 == 0,
        "login directory must belong to this user and deny group and other writes"
    );
    Ok(())
}

pub(super) fn configure(home: &Path, engine: &Path, mode: Mode) -> Result<bool> {
    ensure!(home.is_absolute(), "expected an absolute home directory");
    let expected = plist(engine)?;
    if matches!(mode, Mode::On) {
        let meta =
            fs::metadata(engine).with_context(|| format!("locating {}", engine.display()))?;
        ensure!(
            meta.is_file(),
            "expected an executable engine at {}",
            engine.display()
        );
        rustix::fs::accessat(
            rustix::fs::CWD,
            engine,
            rustix::fs::Access::EXEC_OK,
            AtFlags::empty(),
        )
        .with_context(|| format!("cannot execute {}", engine.display()))?;
    }
    let uid = rustix::process::geteuid().as_raw();
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = open(home, flags, FileMode::empty())?;
    let mut path = home.to_owned();
    for component in ["Library", "LaunchAgents"] {
        trusted_directory(&fstat(&dir)?, uid)?;
        path.push(component);
        if matches!(mode, Mode::On) {
            match mkdirat(&dir, component, FileMode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
        }
        dir = match openat(&dir, component, flags, FileMode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(false),
            Err(e) => return Err(e.into()),
        };
    }
    let directory = File::from(dir);
    trusted_directory(&fstat(&directory)?, uid)?;
    directory.lock()?;
    match statat(&directory, NAME, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(named) => {
            let conflict =
                || anyhow::anyhow!("conflicting login entry at {}", path.join(NAME).display());
            let matches = |st: &Stat| {
                FileType::from_raw_mode(st.st_mode) == FileType::RegularFile
                    && st.st_uid == uid
                    && st.st_nlink == 1
                    && st.st_mode & 0o7777 == 0o600
                    && st.st_size == expected.len() as i64
                    && (st.st_dev, st.st_ino) == (named.st_dev, named.st_ino)
            };
            if !matches(&named) {
                return Err(conflict());
            }
            let mut marker = [0_u8; 64];
            let length = rustix::fs::lgetxattr(path.join(NAME), OWNER_ATTR, &mut marker[..])
                .map_err(|_| conflict())?;
            if marker[..length] != *owner_marker(&named).as_bytes() {
                return Err(conflict());
            }
            let file = File::from(openat(
                &directory,
                NAME,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                FileMode::empty(),
            )?);
            if !matches(&fstat(&file)?) {
                return Err(conflict());
            }
            let mut contents = Vec::new();
            (&file)
                .take(expected.len() as u64 + 1)
                .read_to_end(&mut contents)?;
            if contents != expected.as_bytes()
                || !matches(&statat(&directory, NAME, AtFlags::SYMLINK_NOFOLLOW)?)
            {
                return Err(conflict());
            }
            if matches!(mode, Mode::Off) {
                unlinkat(&directory, NAME, AtFlags::empty())?;
                return Ok(false);
            }
            Ok(true)
        }
        Err(Errno::NOENT) => {
            if matches!(mode, Mode::On) {
                publish(&directory, expected.as_bytes())?;
                return Ok(true);
            }
            Ok(false)
        }
        Err(e) => bail!(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    #[test]
    fn manages_only_the_expected_entry_and_accepts_missing_engine_on_removal() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let home = fixture.path();
        let engine = home.join("App & <Tools>").join("navak-engine");
        let dest = home.join("Library/LaunchAgents").join(NAME);
        assert!(!configure(home, &engine, Mode::Status)?);
        assert!(!configure(home, &engine, Mode::Off)?);
        assert!(configure(home, &engine, Mode::On).is_err());
        assert!(!home.join("Library").exists());

        fs::create_dir(home.join("App & <Tools>"))?;
        fs::write(&engine, b"fixture")?;
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o600))?;
        assert!(configure(home, &engine, Mode::On).is_err());
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
        assert!(configure(home, &engine, Mode::On)?);
        let bytes = fs::read_to_string(&dest)?;
        assert!(
            bytes.contains("App &amp; &lt;Tools&gt;/navak-engine</string><string>--foreground")
        );
        assert!(configure(home, &engine, Mode::On)?);
        assert!(configure(home, &engine, Mode::Status)?);
        fs::remove_file(&engine)?;
        assert!(!configure(home, &engine, Mode::Off)?);
        assert!(!configure(home, &engine, Mode::Off)?);
        assert!(!dest.exists());
        Ok(())
    }

    #[test]
    fn refuses_exact_bytes_with_extra_links_or_unsafe_permissions() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let home = fixture.path();
        let engine = home.join("navak-engine");
        fs::write(&engine, b"fixture")?;
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
        assert!(configure(home, &engine, Mode::On)?);
        let dir = home.join("Library/LaunchAgents");
        let dest = dir.join(NAME);
        let alias = home.join("alias");
        fs::hard_link(&dest, &alias)?;
        for mode in [Mode::On, Mode::Status, Mode::Off] {
            assert!(configure(home, &engine, mode).is_err());
        }
        fs::remove_file(alias)?;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o666))?;
        assert!(configure(home, &engine, Mode::Off).is_err());
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o600))?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777))?;
        assert!(configure(home, &engine, Mode::Off).is_err());
        assert_eq!(fs::read_to_string(dest)?, plist(&engine)?);
        Ok(())
    }

    #[test]
    fn refuses_a_same_user_copy_even_with_exact_bytes_and_permissions() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let home = fixture.path();
        let engine = home.join("navak-engine");
        fs::write(&engine, b"fixture")?;
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
        assert!(configure(home, &engine, Mode::On)?);
        let entry = home.join("Library/LaunchAgents").join(NAME);
        let original = home.join("installed");
        fs::rename(&entry, &original)?;
        fs::copy(&original, &entry)?;
        for mode in [Mode::On, Mode::Off, Mode::Status] {
            assert!(configure(home, &engine, mode).is_err());
        }
        assert_eq!(fs::read(entry)?, fs::read(original)?);
        Ok(())
    }

    #[test]
    fn keeps_foreign_files_and_symlinks() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let home = fixture.path();
        let dir = home.join("Library/LaunchAgents");
        let engine = home.join("navak-engine");
        let foreign = home.join("other");
        fs::write(&engine, b"fixture")?;
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
        fs::write(&foreign, b"retain")?;
        fs::create_dir_all(&dir)?;
        let dest = dir.join(NAME);
        fs::write(&dest, b"retain")?;
        for mode in [Mode::Status, Mode::On, Mode::Off] {
            assert!(configure(home, &engine, mode).is_err());
            assert_eq!(fs::read(&dest)?, b"retain");
        }
        fs::remove_file(&dest)?;
        symlink(&foreign, &dest)?;
        assert!(configure(home, &engine, Mode::Off).is_err());
        assert!(dest.is_symlink());
        assert_eq!(fs::read(foreign)?, b"retain");
        Ok(())
    }
}
