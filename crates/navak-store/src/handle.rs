//! [`Store`]: the async-friendly handle over [`Db`].
//!
//! One dedicated thread owns the connection and runs requests in order. This
//! fits SQLite, which serializes writers anyway, and keeps async callers from
//! ever blocking a runtime worker: a call only sends a closure and awaits the
//! reply. Compared with `Arc<Mutex<Connection>>` plus `spawn_blocking`, nobody
//! can forget the `spawn_blocking` at a call site, and the connection never
//! moves between threads.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::mpsc;
use std::thread;

use tokio::sync::{oneshot, watch};

use crate::db::Db;
use crate::error::{Error, Result};

type Job = Box<dyn FnOnce(&mut Db) + Send>;

/// A cheap-to-clone handle to the database thread.
///
/// The thread stops, and the connection closes, when the last handle is dropped
/// and queued requests have run.
#[derive(Debug, Clone)]
pub struct Store {
    jobs: mpsc::Sender<Job>,
    revision: watch::Receiver<u64>,
}

impl Store {
    /// Opens the database at `path` and starts its thread.
    ///
    /// Blocking (it opens and migrates the file): call it before starting the
    /// runtime or inside `spawn_blocking`.
    ///
    /// # Errors
    /// Everything [`Db::open`] can fail with, or [`Error::Thread`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::spawn(Db::open(path)?)
    }

    /// Starts a thread serving an already open database (for tests, an
    /// in-memory one).
    ///
    /// # Errors
    /// [`Error::Thread`] when the thread cannot be created.
    pub fn spawn(mut db: Db) -> Result<Self> {
        let (jobs, inbox) = mpsc::channel::<Job>();
        let (revision_tx, revision) = watch::channel(db.list_revision()?);
        thread::Builder::new()
            .name("navak-store".to_owned())
            .spawn(move || {
                for job in inbox {
                    job(&mut db);
                    // Checked after every request, whoever made it, so a
                    // change of the list cannot go unnoticed because its
                    // writer forgot to announce it.
                    if let Ok(now) = db.list_revision() {
                        revision_tx.send_if_modified(|seen| {
                            let changed = *seen != now;
                            *seen = now;
                            changed
                        });
                    }
                }
            })
            .map_err(Error::Thread)?;
        Ok(Self { jobs, revision })
    }

    /// The revision of the session list ([`Db::list_revision`]), updated
    /// after every request that changed it.
    pub fn list_revisions(&self) -> watch::Receiver<u64> {
        self.revision.clone()
    }

    /// Runs `f` on the database thread and returns its result.
    ///
    /// Keep `f` short: requests run one at a time.
    ///
    /// # Errors
    /// Whatever `f` returns, [`Error::Closed`] if the thread is gone, or
    /// [`Error::Panicked`] if `f` panicked.
    pub async fn call<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Db) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.submit(f, move |result| {
            let _ = tx.send(result);
        })?;
        rx.await.map_err(|_| Error::Closed)?
    }

    /// Runs a synchronous request on the database thread and blocks the caller
    /// for its result. Async callers should await [`Store::call`] when possible.
    ///
    /// # Errors
    /// As [`Store::call`].
    pub fn call_blocking<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Db) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel(1);
        self.submit(f, move |result| {
            let _ = tx.send(result);
        })?;
        rx.recv().map_err(|_| Error::Closed)?
    }

    fn submit<R, F>(&self, f: F, reply: impl FnOnce(Result<R>) + Send + 'static) -> Result<()>
    where
        F: FnOnce(&mut Db) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let job: Job = Box::new(move |db| {
            // A panicking request must not take the thread, and with it every
            // other caller, down. Any open transaction is rolled back when its
            // guard unwinds, so the connection stays consistent.
            let result = catch_unwind(AssertUnwindSafe(|| f(db))).unwrap_or(Err(Error::Panicked));
            // The caller may have given up waiting; that is not an error here.
            reply(result);
        });
        self.jobs.send(job).map_err(|_| Error::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::tests::new_session;

    fn store() -> Store {
        Store::spawn(Db::open_in_memory().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn call_should_run_on_the_store_thread_and_return_the_result() {
        let store = store();
        let created = store
            .call(|db| db.create_session(&new_session(r"C:\p")))
            .await
            .unwrap();

        let id = created.id.clone();
        let fetched = store.clone().call(move |db| db.session(&id)).await.unwrap();

        assert_eq!(fetched, created);
    }

    #[tokio::test]
    async fn call_should_survive_a_panicking_request() {
        let store = store();
        let panicked = store
            .call(|_| -> Result<()> { panic!("request bug") })
            .await;

        let after = store.call(|db| db.setting("k")).await;

        assert!(matches!(
            (panicked, after),
            (Err(Error::Panicked), Ok(None))
        ));
    }

    #[test]
    fn call_blocking_should_work_outside_a_runtime() {
        let store = store();

        store.call_blocking(|db| db.set_setting("k", "v")).unwrap();

        assert_eq!(
            store
                .call_blocking(|db| db.setting("k"))
                .unwrap()
                .as_deref(),
            Some("v")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_synchronous_callback_can_use_the_store_from_a_current_thread_runtime() {
        let store = store();
        store
            .call_blocking(|db| db.set_setting("linked", "1"))
            .unwrap();
        assert_eq!(
            store
                .call(|db| db.setting("linked"))
                .await
                .unwrap()
                .as_deref(),
            Some("1")
        );
    }
}
