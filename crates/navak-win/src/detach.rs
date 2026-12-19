//! Starting a program that outlives its starter and inherits none of its handles.
//!
//! `std::process::Command` always creates the child with `bInheritHandles = TRUE`, so the
//! child receives every inheritable handle of the parent, including the parent's own stdout
//! and stderr when those were pipes given to it by its caller. A long-lived child started that
//! way keeps the caller's pipe open: `navak sessions --json | jq`, `$(navak …)` or a test's
//! `Command::output()` then waits until the child exits. [`spawn_detached`] calls
//! `CreateProcessW` itself with `bInheritHandles = FALSE`; the child gets no console, no
//! standard handles of ours, its own process group, and leaves the caller's job when the job
//! allows it.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CreateProcessW, DETACHED_PROCESS,
    PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};

use crate::Error;
use crate::autostart::command_line;

/// Starts `program` with `args`, fully detached, and returns its process id.
///
/// - No handle of the caller is inherited, so pipes the caller's own caller is reading close
///   when the caller exits, however long the child runs.
/// - No console window (`DETACHED_PROCESS`), and its own process group, so a Ctrl+C in the
///   caller's console does not reach it.
/// - It breaks away from the caller's job object (`CREATE_BREAKAWAY_FROM_JOB`); a job that
///   forbids breaking away refuses the flag with "access denied", and the start is retried
///   without it, leaving the child in that job.
/// - The environment is inherited; the working directory is `cwd` or the caller's.
///
/// Arguments are quoted by the same rules as [`command_line`], so the child sees them exactly.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if the program, an argument or `cwd` contains a NUL character.
/// - [`Error::Os`] if `CreateProcessW` fails.
pub fn spawn_detached(program: &Path, args: &[&str], cwd: Option<&Path>) -> Result<u32, Error> {
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    match create(program, args, cwd, base | CREATE_BREAKAWAY_FROM_JOB) {
        Err(Error::Os { source, .. })
            if source.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) =>
        {
            create(program, args, cwd, base)
        }
        other => other,
    }
}

fn create(
    program: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    flags: PROCESS_CREATION_FLAGS,
) -> Result<u32, Error> {
    let application = wide_nul(program.as_os_str())?;
    // `CreateProcessW` may write into the command line buffer, so it must be mutable and owned.
    let mut line = wide_nul(OsStr::new(&command_line(program, args)))?;
    let directory = cwd.map(|dir| wide_nul(dir.as_os_str())).transpose()?;
    let startup = STARTUPINFOW {
        // The struct is under 200 bytes; the cast cannot truncate.
        cb: size_of::<STARTUPINFOW>() as u32,
        // SAFETY: `STARTUPINFOW` is a plain C struct for which all-zero is the documented
        // "no special start-up options" value (no `STARTF_USESTDHANDLES`, no desktop or title).
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: plain C struct of handles and ids that `CreateProcessW` fills in.
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `application`, `line` and `directory` are live NUL-terminated UTF-16 buffers that
    // outlive the call; `line` is mutable as the function requires. Null security attributes
    // give default, non-inheritable process and thread handles. `bInheritHandles` is 0, the
    // point of this function. A null environment inherits the caller's. `startup` and `info`
    // are valid for reads and writes respectively for the duration of the call.
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            flags,
            ptr::null(),
            directory.as_ref().map_or(ptr::null(), |d| d.as_ptr()),
            &raw const startup,
            &raw mut info,
        )
    };
    if created == 0 {
        return Err(Error::last_os_error("CreateProcessW"));
    }
    // SAFETY: on success both handles are fresh, valid and owned by us alone; wrapping them
    // right away closes them when this function returns, on every path.
    let (_process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        )
    };
    Ok(info.dwProcessId)
}

/// NUL-terminated UTF-16, rejecting interior NULs that would silently truncate the text.
fn wide_nul(text: &OsStr) -> Result<Vec<u16>, Error> {
    let mut wide: Vec<u16> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(Error::InvalidArgument {
            reason: "a program path, argument or directory contains a NUL character",
        });
    }
    wide.push(0);
    Ok(wide)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_nul_should_reject_an_interior_nul() {
        assert!(matches!(
            wide_nul(OsStr::new("a\0b")),
            Err(Error::InvalidArgument { .. })
        ));
    }

    #[test]
    fn spawn_detached_should_report_a_missing_program() {
        let result = spawn_detached(Path::new(r"C:\definitely\not\here.exe"), &[], None);

        assert!(matches!(
            result,
            Err(Error::Os {
                api: "CreateProcessW",
                ..
            })
        ));
    }
}
