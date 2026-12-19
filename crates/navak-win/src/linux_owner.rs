//! Process-group lifetime for Linux agent sessions.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::Arc;

// POSIX.1-2024 _Fork skips libc atfork handlers. Such a handler could take a
// lock left behind by another engine thread in Command's post-fork child.
unsafe extern "C" {
    fn _Fork() -> libc::pid_t;
}

/// Prepare one command for execution as the leader of a private Unix session.
/// The caller retains the returned writer for the lifetime of the session.
/// With all writers closed an independent reader kills its own process group.
///
/// # Errors
/// Returns descriptor allocation errors. Setup errors in the child are
/// reported by the usual Command::spawn exec-error pipe.
pub fn watch_owner(command: &mut Command) -> io::Result<Arc<OwnedFd>> {
    let (reader, writer) = io::pipe()?;
    // Command's stdio setup must not replace the reader, even if the
    // embedding process started with one of its standard descriptors closed.
    let reader = rustix::io::fcntl_dupfd_cloexec(reader, libc::STDERR_FILENO + 1)?;
    let writer = Arc::new(rustix::io::fcntl_dupfd_cloexec(
        writer,
        libc::STDERR_FILENO + 1,
    )?);
    let inherited_writer = Arc::clone(&writer);
    // SAFETY: prepare_child performs only async-signal-safe operations and
    // raw Linux system calls. It allocates nothing and uses no application locks.
    unsafe {
        command.pre_exec(move || prepare_child(&reader, &inherited_writer));
    }
    Ok(writer)
}

fn prepare_child(reader: &OwnedFd, inherited_writer: &OwnedFd) -> io::Result<()> {
    // Relinquish the inherited write end before any startup work. Even a
    // blocked exec cannot keep its dead manager's lease alive. Replacing
    // the fd retains its reserved number and close-on-exec flag.
    // SAFETY: these distinct, live descriptors are held by the pre-exec
    // closure, and only the child's private descriptor table is changed.
    if unsafe {
        libc::dup3(
            reader.as_raw_fd(),
            inherited_writer.as_raw_fd(),
            libc::O_CLOEXEC,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    // Only this pre-exec child and its bootstrap can own these pipe ends.
    // An exec failure or an early reader exit therefore produces EOF.
    let (ready, announce) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
    // SAFETY: both calls take no pointers. The _Fork child only redirects
    // descriptors and execs, or exits without unwinding.
    let helper = unsafe {
        if libc::setsid() < 0 {
            return Err(io::Error::last_os_error());
        }
        _Fork()
    };
    match helper {
        -1 => return Err(io::Error::last_os_error()),
        0 => start_reader(reader, &announce),
        _ => {}
    }
    drop(announce);
    // Reap the short-lived shell before exec. The durable reader is then
    // independent of both the manager and the agent's wait/child handling.
    let mut status = 0;
    loop {
        // SAFETY: wait for this specific child and write to a live stack slot.
        if unsafe { libc::waitpid(helper, &mut status, 0) } != -1 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
    if !libc::WIFEXITED(status) || libc::WEXITSTATUS(status) != 0 {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    let mut marker = [0];
    if rustix::io::retry_on_intr(|| rustix::io::read(&ready, &mut marker))? != 1 || marker != *b"R"
    {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    Ok(())
}

fn start_reader(reader: &OwnedFd, announce: &OwnedFd) -> ! {
    // No command or PID is interpolated. The background command has an
    // explicit stdin redirection because noninteractive sh otherwise uses
    // /dev/null for asynchronous lists. Target 0 designates this
    // process's own group in the newly created Unix session.
    let argv = [
        c"sh".as_ptr(),
        c"-c".as_ptr(),
        c"exec 3<&0 || exit 1; (printf R || exit 1; exec 1>&-; IFS= read -r unused; kill -s KILL 0) <&3 3<&- &".as_ptr(),
        std::ptr::null(),
    ];
    let envp = [std::ptr::null()];
    // SAFETY: all pointers are valid and null-terminated. This is a private
    // descriptor table after _Fork. Only the lease reader and readiness writer
    // survive into the clean shell environment.
    unsafe {
        if libc::dup2(reader.as_raw_fd(), libc::STDIN_FILENO) >= 0
            && libc::dup2(announce.as_raw_fd(), libc::STDOUT_FILENO) >= 0
            && libc::fcntl(libc::STDOUT_FILENO, libc::F_SETFD, 0) >= 0
            && libc::syscall(
                libc::SYS_close_range,
                libc::STDERR_FILENO as u32,
                u32::MAX,
                0_u32,
            ) == 0
        {
            libc::execve(c"/bin/sh".as_ptr(), argv.as_ptr(), envp.as_ptr());
        }
        libc::_exit(1)
    }
}
