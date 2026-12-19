//! Abort an unfinished pairing when its window closes. If CredWriteW is already
//! running, give its rollback time to finish after the native window disappears.
use gpui_kit::{App, AppContext as _};
use navak_win::credential::{self, Secret};
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};

pub(super) struct Lifetime {
    open: AtomicBool,
    writer: Mutex<()>,
}

impl Lifetime {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            open: AtomicBool::new(true),
            writer: Mutex::new(()),
        })
    }
    pub(super) fn open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }
    pub(super) fn close(&self) {
        self.open.store(false, Ordering::Release);
    }

    pub(super) fn save(
        &self,
        target: &str,
        previous: Option<&Secret>,
        next: &Secret,
    ) -> Result<bool, navak_win::Error> {
        let _writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        credential::write_if_current(target, previous, next, || self.open())
    }

    pub(super) fn quit_after_save(self: Arc<Self>, cx: &mut App) {
        self.close();
        if self.writer.try_lock().is_ok() {
            cx.quit();
            return;
        }
        let done = cx.background_spawn(async move {
            let _writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        });
        cx.spawn(async move |cx| {
            done.await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
}
