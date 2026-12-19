//! Active subscribers to the same page share a bounded projection read.
use super::{List, ReadError, Source};
use navak_store::Store;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::{Semaphore, watch};

pub(super) struct Observers {
    pages: Mutex<HashMap<List, Weak<Page>>>,
    scan: Arc<Semaphore>,
}

struct Page {
    samples: watch::Receiver<Option<String>>,
    refresh: watch::Sender<()>,
}

pub(super) struct Subscription {
    _page: Arc<Page>,
    samples: watch::Receiver<Option<String>>,
}

impl Subscription {
    pub(super) async fn differs_from(&mut self, expected: &str) -> bool {
        while self.samples.changed().await.is_ok() {
            if self
                .samples
                .borrow_and_update()
                .as_deref()
                .is_some_and(|cursor| cursor != expected)
            {
                return true;
            }
        }
        false
    }
}

impl Observers {
    pub(super) fn new() -> Self {
        Self {
            pages: Mutex::new(HashMap::new()),
            scan: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) fn subscribe(
        &self,
        source: &Arc<Source>,
        store: &Store,
        query: List,
    ) -> Result<Subscription, ReadError> {
        let mut pages = self.pages.lock().map_err(|_| ReadError::Unavailable)?;
        pages.retain(|_, page| page.strong_count() > 0);
        let page = if let Some(page) = pages.get(&query).and_then(Weak::upgrade) {
            page
        } else {
            let (publish, samples) = watch::channel(None);
            let (refresh, requested) = watch::channel(());
            let page = Arc::new(Page { samples, refresh });
            pages.insert(query, Arc::downgrade(&page));
            tokio::spawn(observe(
                source.clone(),
                store.clone(),
                query,
                requested,
                publish,
                self.scan.clone(),
            ));
            page
        };
        let mut samples = page.samples.clone();
        samples.mark_unchanged();
        // Recheck folder visibility and masking even if no SQLite row changed
        // during the gap between the page read and this subscription.
        page.refresh.send_replace(());
        Ok(Subscription {
            _page: page,
            samples,
        })
    }
}

async fn observe(
    source: Arc<Source>,
    store: Store,
    query: List,
    mut requested: watch::Receiver<()>,
    publish: watch::Sender<Option<String>>,
    scan: Arc<Semaphore>,
) {
    let mut revisions = store.list_revisions();
    loop {
        tokio::select! {
            biased;
            () = publish.closed() => return,
            result = requested.changed() => if result.is_err() { return },
            result = revisions.changed() => if result.is_err() { return },
        }
        // One scan covers a burst of writes and all peers watching this page.
        tokio::select! {
            () = publish.closed() => return,
            () = tokio::time::sleep(Duration::from_millis(500)) => {},
        }
        let permit = tokio::select! {
            () = publish.closed() => return,
            result = scan.clone().acquire_owned() => match result { Ok(p) => p, Err(_) => return },
        };
        requested.mark_unchanged();
        revisions.mark_unchanged();
        let source = source.clone();
        let store = store.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            source
                .sessions(
                    &store,
                    query,
                    &navak_sessions::folders::FolderCache::system(),
                )
                .ok()
                .map(|page| page.list_cursor)
        })
        .await
        .unwrap_or(None);
        // An inconclusive read must not disclose a revision or end a stream early.
        publish.send_replace(sample);
    }
}
