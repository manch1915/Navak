//! Validation of locally installed Windows native messaging manifests.
use std::borrow::Cow;
use std::fs;
use std::io::Read as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Component, Path, PathBuf, Prefix};

use crate::manifest::{Family, FirefoxManifest, HostManifest};
use crate::{FIREFOX_EXTENSION_ID, HOST_NAME, extension_origin};
use anyhow::{Context as _, ensure};

/// Pins a local regular file and its ancestors without following links.
///
/// # Errors
///
/// Returns an error for nonlocal, missing or linked paths.
pub fn local_file(path: &Path) -> anyhow::Result<navak_files::PinnedLocalFile> {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        anyhow::bail!("expected an absolute local file");
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        anyhow::bail!("expected a local drive");
    };
    ensure!(
        path.is_absolute() && navak_win::file_links::is_local_drive(drive),
        "expected an absolute path on a local drive"
    );
    let dir = path.parent().context("expected a parent directory")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("expected a file name")?;
    Ok(navak_files::Root::pin_local_file(
        dir,
        &navak_files::RelPath::parse(name)?,
    )?)
}

/// Reads the browser-specific manifest and checks its executable and sibling engine.
///
/// # Errors
///
/// Returns an error for an invalid document, a foreign extension or a missing local binary.
pub fn check_manifest(path: &Path, family: Family) -> anyhow::Result<String> {
    const MAX_MANIFEST: u64 = 64 * 1024;
    let mut file = local_file(path)?;
    let mut data = Vec::new();
    file.file().take(MAX_MANIFEST + 1).read_to_end(&mut data)?;
    file.check_plain()?;
    ensure!(
        data.len() as u64 <= MAX_MANIFEST,
        "manifest exceeds {MAX_MANIFEST} bytes"
    );
    let (name, kind, host) = match family {
        Family::Chromium => {
            let m: HostManifest = serde_json::from_slice(&data)?;
            ensure!(
                m.allowed_origins == [extension_origin()],
                "allowed_origins must contain only the Navak extension"
            );
            (m.name, m.kind, m.path)
        }
        Family::Firefox => {
            let m: FirefoxManifest = serde_json::from_slice(&data)?;
            ensure!(
                m.allowed_extensions == [FIREFOX_EXTENSION_ID],
                "allowed_extensions must contain only the Navak Firefox add-on"
            );
            (m.name, m.kind, m.path)
        }
    };
    ensure!(
        name == HOST_NAME && kind == "stdio",
        "expected host {HOST_NAME} with type stdio"
    );
    let exe = Path::new(&host);
    ensure!(
        exe.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("navak-browser-host.exe")),
        "expected navak-browser-host.exe"
    );
    local_file(exe)?.check_plain()?;
    local_file(&exe.with_file_name("navak-engine.exe"))
        .context("expected navak-engine.exe beside the native host")?
        .check_plain()?;
    Ok(host)
}

/// Checks the two arguments Firefox supplies for this installed native host.
///
/// # Errors
///
/// Rejects other add-ons, other manifest locations and manifests for another installation.
pub fn check_firefox_launch(
    args: &[String],
    local: &Path,
    current_exe: &Path,
) -> anyhow::Result<()> {
    let [given, id] = args else {
        anyhow::bail!("expected the Firefox manifest path and add-on ID")
    };
    ensure!(id == FIREFOX_EXTENSION_ID, "Firefox add-on is not allowed");
    ensure!(
        local.is_absolute(),
        "expected an absolute local app data directory"
    );
    let expected = Family::Firefox.path(local);
    let supplied = Path::new(given).as_os_str();
    ensure!(
        supplied == registration_path(&expected).as_os_str() || supplied == expected.as_os_str(),
        "unexpected Firefox native host manifest path"
    );
    let manifest = local_file(&expected)?;
    const FILE_SHARE_READ: u32 = 1;
    let _contents = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&expected)?;
    let host = check_manifest(&expected, Family::Firefox)?;
    let current = local_file(current_exe)?;
    let declared = local_file(Path::new(&host))?;
    ensure!(
        fs::canonicalize(&host)? == fs::canonicalize(current_exe)?,
        "Firefox manifest points to another installation"
    );
    current.check_plain()?;
    declared.check_plain()?;
    manifest.check_plain()?;
    Ok(())
}

/// The ordinary local Windows spelling written by install. Preserve case and
/// leave paths whose meaning changes under ordinary Win32 rules as supplied.
/// The calculation also works when the installation has already been removed.
pub fn registration_path(path: &Path) -> Cow<'_, Path> {
    let mut parts = path.components();
    let (Some(Component::Prefix(prefix)), Some(Component::RootDir)) = (parts.next(), parts.next())
    else {
        return path.into();
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return path.into();
    }
    // Prefix::kind uppercases drive letters. Keep the original UTF-16 spelling.
    let Some(drive) = prefix.as_os_str().to_str() else {
        return path.into();
    };
    let drive = drive.strip_prefix(r"\\?\").unwrap_or(drive);
    let mut plain = PathBuf::from(format!(r"{drive}\"));
    for part in parts {
        let Component::Normal(name) = part else {
            return path.into();
        };
        if !name
            .to_str()
            .is_some_and(|s| navak_files::RelPath::root().join(s).is_ok())
        {
            return path.into();
        }
        plain.push(name);
    }
    plain.into()
}
