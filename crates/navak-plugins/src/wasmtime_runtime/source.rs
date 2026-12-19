//! Open the installed component once and hash the exact buffer sent to the compiler.
use std::fs::File;
use std::io::Read;
use std::path::Path;

use super::{CallError, LoadRequest, WASM_FILE, load_error};
use crate::PackageLimits;

pub(super) fn component_bytes(request: &LoadRequest) -> Result<Vec<u8>, CallError> {
    let bytes = read_installed(&request.dir)?;
    if !request
        .wasm_sha256
        .eq_ignore_ascii_case(&crate::package::wasm_sha256(&bytes))
    {
        return Err(load_error("component differs from the signed package"));
    }
    Ok(bytes)
}

fn read_regular(file: &mut File) -> Result<Vec<u8>, CallError> {
    let maximum = PackageLimits::default().max_file_bytes;
    let metadata = file.metadata().map_err(load_error)?;
    if !metadata.is_file() || metadata.len() > maximum {
        return Err(load_error(
            "component must be a regular file within the package size limit",
        ));
    }
    let mut bytes = Vec::new();
    file.take(maximum + 1)
        .read_to_end(&mut bytes)
        .map_err(load_error)?;
    if bytes.len() as u64 > maximum {
        return Err(load_error("component exceeds the package file size limit"));
    }
    Ok(bytes)
}

#[cfg(windows)]
fn read_installed(dir: &Path) -> Result<Vec<u8>, CallError> {
    use navak_files::{RelPath, Root};
    let name = RelPath::parse(WASM_FILE).map_err(load_error)?;
    let mut pinned = Root::pin_local_file(dir, &name).map_err(load_error)?;
    pinned.check_plain().map_err(load_error)?;
    let bytes = read_regular(pinned.file())?;
    pinned.check_plain().map_err(load_error)?;
    Ok(bytes)
}

#[cfg(unix)]
fn read_installed(dir: &Path) -> Result<Vec<u8>, CallError> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::path::Component;
    let mut parts = dir.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(load_error("plugin installation directory must be absolute"));
    }
    #[cfg(target_os = "linux")]
    let directory_access = OFlags::PATH;
    #[cfg(not(target_os = "linux"))]
    let directory_access = OFlags::RDONLY;
    let flags = directory_access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut parent = open("/", flags, Mode::empty()).map_err(load_error)?;
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(load_error("invalid plugin installation directory"));
        };
        parent = openat(&parent, name, flags, Mode::empty()).map_err(load_error)?;
    }
    let read =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let leaf = openat(&parent, WASM_FILE, read, Mode::empty()).map_err(load_error)?;
    read_regular(&mut File::from(leaf))
}

#[cfg(not(any(unix, windows)))]
fn read_installed(_: &Path) -> Result<Vec<u8>, CallError> {
    Err(load_error(
        "local component pinning is unavailable on this platform",
    ))
}
