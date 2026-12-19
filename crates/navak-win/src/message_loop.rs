//! A Win32 message loop for a thread that owns hidden windows, such as the
//! notification-area icon.
//!
//! The engine has no GUI thread of its own, but `Shell_NotifyIconW` delivers
//! clicks as window messages, so whatever thread creates the icon must pump
//! messages. This module gives that thread a loop and gives every other thread
//! a way to stop it.

use std::sync::{Arc, Mutex, PoisonError};

use windows_sys::Win32::Foundation::ERROR_INVALID_THREAD_ID;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    TranslateMessage, WM_APP, WM_QUIT,
};

use crate::Error;

/// The thread message [`QueueHandle::wake`] posts. In the `WM_APP` range,
/// which Windows leaves to the application, and posted to the thread rather
/// than a window, so no window procedure ever sees it.
const WM_WAKE: u32 = WM_APP + 0x51;

/// A handle to the message queue of one thread, usable from any thread to stop
/// that thread's [`run`] loop.
///
/// Windows keeps a thread id unique only while the thread lives, then may
/// give the number to another thread. So the handle also holds the thread's
/// liveness: once the thread has ended, every post fails, and a post holds
/// the liveness lock, so the thread cannot end in the middle of one.
#[derive(Clone, Debug)]
pub struct QueueHandle {
    thread_id: u32,
    alive: Arc<Mutex<bool>>,
}

impl PartialEq for QueueHandle {
    fn eq(&self, other: &Self) -> bool {
        self.thread_id == other.thread_id && Arc::ptr_eq(&self.alive, &other.alive)
    }
}

impl Eq for QueueHandle {}

/// Marks the thread's handles dead when the thread ends: thread-local
/// destructors run on the thread before its id is released.
struct Liveness(Arc<Mutex<bool>>);

impl Drop for Liveness {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = false;
    }
}

thread_local! {
    static LIVENESS: Liveness = Liveness(Arc::new(Mutex::new(true)));
}

impl QueueHandle {
    /// The id of the thread whose queue this is.
    pub fn thread_id(&self) -> u32 {
        self.thread_id
    }

    /// Posts `message` to the thread while it is known to be alive.
    fn post(&self, message: u32) -> Result<(), Error> {
        let alive = self.alive.lock().unwrap_or_else(PoisonError::into_inner);
        if !*alive {
            // What Windows says for a thread id that names no thread.
            return Err(Error::Os {
                api: "PostThreadMessageW",
                source: std::io::Error::from_raw_os_error(ERROR_INVALID_THREAD_ID as i32),
            });
        }
        // SAFETY: `PostThreadMessageW` only copies the four plain values into
        // the target queue; the message carries no pointers and goes to the
        // thread, not to a window, so no window procedure interprets it. The
        // lock held above keeps the thread, and so its id, alive meanwhile.
        let ok = unsafe { PostThreadMessageW(self.thread_id, message, 0, 0) };
        drop(alive);
        if ok == 0 {
            return Err(Error::last_os_error("PostThreadMessageW"));
        }
        Ok(())
    }

    /// Makes the loop on the queue's thread call its `on_wake` callback
    /// (see [`run_with`]). Wakes posted before the loop drains them may be
    /// merged into one call, so the callback should drain a channel rather
    /// than expect one call per wake.
    ///
    /// # Errors
    /// [`Error::Os`] if the thread is gone or its queue is full.
    pub fn wake(&self) -> Result<(), Error> {
        self.post(WM_WAKE)
    }

    /// Asks the loop on the queue's thread to return.
    ///
    /// The request is queued behind messages already waiting, so the loop
    /// finishes dispatching them first.
    ///
    /// # Errors
    /// [`Error::Os`] if the thread is gone or its queue is full.
    pub fn quit(&self) -> Result<(), Error> {
        self.post(WM_QUIT)
    }
}

/// Makes sure the calling thread has a message queue and returns a handle to it.
///
/// Windows creates a thread's queue lazily, on its first call to a window
/// function; until then `PostThreadMessageW` to it fails. Calling this before
/// handing the handle to another thread closes that window.
pub fn prepare_queue() -> QueueHandle {
    let mut msg = MSG::default();
    // SAFETY: `msg` is a valid, writable `MSG`; with `PM_NOREMOVE` nothing is
    // taken off the queue, the call exists only for its side effect of
    // creating the queue.
    unsafe { PeekMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
    // SAFETY: no preconditions.
    let thread_id = unsafe { GetCurrentThreadId() };
    let alive = LIVENESS.with(|liveness| Arc::clone(&liveness.0));
    QueueHandle { thread_id, alive }
}

/// Pumps the calling thread's messages until [`QueueHandle::quit`] is called
/// for this thread (or anything else posts `WM_QUIT`).
///
/// Messages for windows of this thread are dispatched to their window
/// procedures, which is where the notification-area icon sees its clicks.
///
/// # Errors
/// [`Error::Os`] if `GetMessageW` reports a failure.
pub fn run() -> Result<(), Error> {
    run_with(|| {})
}

/// Like [`run`], and calls `on_wake` on this thread each time another
/// thread calls [`QueueHandle::wake`]. This is how async code hands work to
/// a thread that is blocked in `GetMessageW`: push it into a channel, then
/// wake the thread.
///
/// # Errors
/// [`Error::Os`] if `GetMessageW` reports a failure.
pub fn run_with(mut on_wake: impl FnMut()) -> Result<(), Error> {
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid, writable `MSG`; a null window asks for
        // every message of this thread.
        let got = unsafe { GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) };
        match got {
            0 => return Ok(()),
            -1 => return Err(Error::last_os_error("GetMessageW")),
            _ if msg.hwnd.is_null() && msg.message == WM_WAKE => on_wake(),
            _ => {
                // SAFETY: `msg` was just filled by `GetMessageW`.
                unsafe {
                    TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn quit_from_another_thread_ends_the_loop() {
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let handle = prepare_queue();
            tx.send(handle).unwrap();
            run()
        });
        let handle = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(handle.thread_id(), 0);
        handle.quit().unwrap();
        let joined = worker.join().unwrap();
        assert!(joined.is_ok(), "{joined:?}");
    }

    #[test]
    fn wake_runs_the_callback_on_the_loop_thread() {
        let (tx, rx) = mpsc::channel();
        let (work_tx, work_rx) = mpsc::channel::<u32>();
        let worker = std::thread::spawn(move || {
            let handle = prepare_queue();
            let loop_thread = std::thread::current().id();
            tx.send(handle).unwrap();
            let mut seen = Vec::new();
            run_with(|| {
                assert_eq!(std::thread::current().id(), loop_thread);
                seen.extend(work_rx.try_iter());
            })
            .map(|()| seen)
        });
        let handle = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        for n in 1..=3 {
            work_tx.send(n).unwrap();
            handle.wake().unwrap();
        }
        handle.quit().unwrap();
        // The quit is queued behind the wakes, so all three arrive first.
        assert_eq!(worker.join().unwrap().unwrap(), [1, 2, 3]);
    }

    #[test]
    fn a_copy_outliving_its_thread_never_reaches_the_next_owner_of_its_id() {
        // A thread with a loop, counting its wakes: the next owner of the
        // number once the first thread is gone.
        let (tx, rx) = mpsc::channel();
        let next = std::thread::spawn(move || {
            let handle = prepare_queue();
            tx.send(handle).unwrap();
            let mut wakes = 0;
            run_with(|| wakes += 1).map(|()| wakes)
        });
        let next_owner = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let first = std::thread::spawn(prepare_queue).join().unwrap();
        let mut stale = first.clone();
        // Windows reuses thread ids; here the reuse is made explicit.
        stale.thread_id = next_owner.thread_id();
        assert!(
            stale.wake().is_err(),
            "a copy of a finished thread's handle woke another thread"
        );
        assert!(stale.quit().is_err());
        next_owner.quit().unwrap();
        assert_eq!(
            next.join().unwrap().unwrap(),
            0,
            "the other thread was woken"
        );
    }

    #[test]
    fn quitting_a_finished_thread_fails_cleanly() {
        let handle = std::thread::spawn(prepare_queue).join().unwrap();
        assert!(handle.quit().is_err());
    }
}
