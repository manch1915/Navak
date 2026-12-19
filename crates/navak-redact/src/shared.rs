//! One set of known values for a whole process, updated while it runs, and redactors that
//! always mask with its newest state.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use crate::known::KnownSecrets;
use crate::redactor::{Lang, Redactor};
use crate::rules::Rules;

/// The known values of a process, shared by everything that masks text. Cheap to clone:
/// clones are handles to the same set.
///
/// Values added with [`Self::add`] remain known for the process lifetime: a value the owner
/// replaced or deleted may still be in text the process has yet to mask (output printed
/// before the change). Use [`Self::scope`] for temporary credentials. [`fmt::Debug`]
/// shows how many values there are, never the values.
#[derive(Clone, Default)]
pub struct SharedKnown {
    inner: Arc<Shared>,
}

/// Called after the set changed; see [`SharedKnown::on_change`].
type Watcher = Arc<dyn Fn() + Send + Sync>;
type GrowthWatcher = Arc<dyn Fn(Arc<KnownSecrets>) + Send + Sync>;

#[derive(Default)]
struct Shared {
    sets: RwLock<Sets>,
    /// Revision of the effective set, including removals.
    generation: AtomicU64,
    watchers: Mutex<Vec<Watcher>>,
    growth_watchers: Mutex<Vec<GrowthWatcher>>,
    growth_keys: Mutex<std::collections::HashSet<String>>,
    /// A published addition may still be delivering its snapshots outside the set lock.
    notifying_growth: AtomicU64,
}

/// Lifetime of one subscription to newly known secret values.
#[must_use = "keep the subscription while its consumer is alive"]
pub struct GrowthSubscription {
    shared: std::sync::Weak<Shared>,
    watcher: GrowthWatcher,
}

impl fmt::Debug for GrowthSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrowthSubscription").finish_non_exhaustive()
    }
}

impl Drop for GrowthSubscription {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            shared
                .growth_watchers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|watcher| !Arc::ptr_eq(watcher, &self.watcher));
        }
    }
}

#[derive(Default)]
struct Sets {
    permanent: Arc<KnownSecrets>,
    scoped: Vec<Arc<KnownSecrets>>,
    current: Arc<KnownSecrets>,
}

impl Sets {
    fn publish(&mut self) {
        self.current = if self.scoped.is_empty() {
            Arc::clone(&self.permanent)
        } else if self.permanent.is_empty() && self.scoped.len() == 1 {
            Arc::clone(&self.scoped[0])
        } else {
            Arc::new(
                self.permanent
                    .extended(self.scoped.iter().flat_map(|set| set.values())),
            )
        };
    }
}

/// Makes one temporary credential visible to every reader of its shared set.
/// Dropping this registration leaves equal registrations and permanent values intact.
#[must_use = "hold the mask while the credential and its replies are in use"]
pub struct ScopedKnown {
    shared: SharedKnown,
    value: Arc<KnownSecrets>,
}

impl ScopedKnown {
    /// Whether text contains this credential in any recognized form.
    pub fn matches(&self, text: &str) -> bool {
        self.value.matches(text)
    }
}

impl Drop for ScopedKnown {
    fn drop(&mut self) {
        self.shared.update(|sets| {
            sets.scoped.retain(|value| !Arc::ptr_eq(value, &self.value));
            true
        });
    }
}

impl SharedKnown {
    /// A set with no values.
    pub fn new() -> Self {
        Self::default()
    }

    /// A set holding `known` to begin with.
    pub fn from_known(known: KnownSecrets) -> Self {
        let shared = Self::new();
        {
            let mut sets = shared.write();
            sets.permanent = Arc::new(known);
            sets.publish();
        }
        shared
    }

    /// The values as they are now. Later changes do not reach the returned set.
    pub fn current(&self) -> Arc<KnownSecrets> {
        Arc::clone(
            &self
                .inner
                .sets
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .current,
        )
    }

    /// Take one coherent version and matcher for work performed outside the set's lock.
    pub fn snapshot(&self) -> (u64, Arc<KnownSecrets>) {
        let sets = self
            .inner
            .sets
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        (self.generation(), Arc::clone(&sets.current))
    }

    /// Build a short, display-only answer against the current masks, including after a commit.
    pub fn with_current<T>(&self, project: impl FnOnce(&KnownSecrets) -> T) -> T {
        let sets = self
            .inner
            .sets
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        project(&sets.current)
    }

    /// Commit a short, prepared operation only while its reviewed mask is still current.
    /// The callback must not read or update this set, or perform preparation work.
    pub fn at_generation<T>(
        &self,
        expected: u64,
        commit: impl FnOnce(&KnownSecrets) -> T,
    ) -> Option<T> {
        let sets = self
            .inner
            .sets
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        (self.generation() == expected).then(|| commit(&sets.current))
    }

    /// A coherent revision and matcher only after all published growth notifications
    /// have reached their consumers. Earlier callbacks may finish after newer ones.
    pub fn settled_snapshot(&self) -> Option<(u64, Arc<KnownSecrets>)> {
        let sets = self
            .inner
            .sets
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        (self.inner.notifying_growth.load(Ordering::Acquire) == 0)
            .then(|| (self.generation(), Arc::clone(&sets.current)))
    }

    /// A number that changes whenever the values change.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    /// Adds `values` and returns whether the set grew. Values already known, empty ones
    /// and ones shorter than [`crate::MIN_KNOWN_LEN`] leave it as it is.
    pub fn add<I, S>(&self, values: I) -> bool
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.update(|sets| {
            let permanent = sets.permanent.extended(values);
            if sets.permanent.len() == permanent.len() {
                return false;
            }
            sets.permanent = Arc::new(permanent);
            true
        })
    }

    /// Masks a temporary credential until the last owner of its registration releases
    /// it. Values shorter than [`crate::MIN_KNOWN_LEN`] cannot be registered.
    pub fn scope(&self, text: &str) -> Option<ScopedKnown> {
        if text.len() < crate::MIN_KNOWN_LEN {
            return None;
        }
        let value = Arc::new(KnownSecrets::from_values([text]));
        self.update(|sets| {
            sets.scoped.push(Arc::clone(&value));
            true
        });
        Some(ScopedKnown {
            shared: self.clone(),
            value,
        })
    }

    // Each operation only adds or only removes values. A promotion from scoped to
    // permanent changes ownership without changing the effective set or waking readers.
    fn update(&self, edit: impl FnOnce(&mut Sets) -> bool) -> bool {
        let growth = {
            let mut sets = self.write();
            let before = sets.current.len();
            if !edit(&mut sets) {
                return false;
            }
            sets.publish();
            if sets.current.len() == before {
                return false;
            }
            self.inner.generation.fetch_add(1, Ordering::AcqRel);
            (sets.current.len() > before).then(|| {
                let watchers = self
                    .inner
                    .growth_watchers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                self.inner.notifying_growth.fetch_add(1, Ordering::AcqRel);
                (watchers, Arc::clone(&sets.current))
            })
        };
        if let Some((watchers, snapshot)) = growth {
            for watcher in watchers {
                watcher(Arc::clone(&snapshot));
            }
            self.inner.notifying_growth.fetch_sub(1, Ordering::AcqRel);
        }
        self.notify();
        true
    }

    /// Delivers the current nonempty set, then every set that gained a value.
    /// Each snapshot is captured while publishing the addition, including a scoped
    /// registration released before a subscriber runs. Callbacks run outside locks.
    pub fn on_growth(&self, watcher: impl Fn(Arc<KnownSecrets>) + Send + Sync + 'static) {
        let watcher: GrowthWatcher = Arc::new(watcher);
        self.register_growth(&watcher, None);
    }

    /// Install a process-lifetime watcher once for a named consumer of this set.
    pub fn on_growth_once(
        &self,
        key: String,
        watcher: impl Fn(Arc<KnownSecrets>) + Send + Sync + 'static,
    ) {
        let watcher: GrowthWatcher = Arc::new(watcher);
        self.register_growth(&watcher, Some(key));
    }

    /// Observe growth until the returned subscription is dropped.
    /// An update already in progress can still deliver its captured callback after removal.
    pub fn subscribe_growth(
        &self,
        watcher: impl Fn(Arc<KnownSecrets>) + Send + Sync + 'static,
    ) -> GrowthSubscription {
        let watcher: GrowthWatcher = Arc::new(watcher);
        self.register_growth(&watcher, None);
        GrowthSubscription {
            shared: Arc::downgrade(&self.inner),
            watcher,
        }
    }

    fn register_growth(&self, watcher: &GrowthWatcher, key: Option<String>) {
        let current = {
            let sets = self
                .inner
                .sets
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(key) = key
                && !self
                    .inner
                    .growth_keys
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(key)
            {
                return;
            }
            self.inner
                .growth_watchers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Arc::clone(watcher));
            Arc::clone(&sets.current)
        };
        if !current.is_empty() {
            watcher(current);
        }
    }

    fn notify(&self) {
        // Outside the write lock: a watcher may read the set.
        let watchers = self
            .inner
            .watchers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for watcher in watchers {
            watcher();
        }
    }

    /// Calls `watcher` after every change of the set, on the thread that made it, with no
    /// lock held. It is told only that the set changed, never which value changed: a watcher
    /// that needs the set reads [`Self::current`]. Keep it short (wake a task); it runs
    /// on additions and on removal of the last temporary registration.
    pub fn on_change(&self, watcher: impl Fn() + Send + Sync + 'static) {
        self.inner
            .watchers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::new(watcher));
    }

    /// How many values are known.
    pub fn len(&self) -> usize {
        self.current().len()
    }

    /// Whether no value is known.
    pub fn is_empty(&self) -> bool {
        self.current().is_empty()
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Sets> {
        // Only whole sets are stored; poison cannot leave one half written.
        self.inner
            .sets
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for SharedKnown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedKnown")
            .field("count", &self.len())
            .field("generation", &self.generation())
            .finish()
    }
}

/// A [`Redactor`] whose known values follow a [`SharedKnown`]: a value added to the set
/// is masked by the next call. The rules are compiled once.
pub struct LiveRedactor {
    known: SharedKnown,
    // Only an active masking pass should retain a replaced temporary credential.
    permanent: RwLock<Arc<Redactor>>,
}

impl LiveRedactor {
    /// A redactor with `rules`, the values of `known` (as they are now and as they will
    /// be) and labels in `lang`.
    pub fn new(rules: Rules, known: SharedKnown, lang: Lang) -> Self {
        let base = Redactor::new(rules, KnownSecrets::new(), lang);
        let permanent = known
            .inner
            .sets
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .permanent
            .clone();
        Self {
            known,
            permanent: RwLock::new(Arc::new(base.with_known(permanent))),
        }
    }

    /// The redactor for the values as they are now. Hold it for one job (a pass, a
    /// request), not for the life of the caller: values added later are not in it.
    pub fn get(&self) -> Arc<Redactor> {
        let sets = self
            .known
            .inner
            .sets
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let cached = self
            .permanent
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if std::ptr::eq(cached.known(), sets.current.as_ref()) {
            return Arc::clone(&cached);
        }
        let next = Arc::new(cached.with_known(Arc::clone(&sets.current)));
        if sets.scoped.is_empty() {
            drop(cached);
            *self
                .permanent
                .write()
                .unwrap_or_else(PoisonError::into_inner) = Arc::clone(&next);
        }
        next
    }

    /// The shared set this redactor follows.
    pub fn known(&self) -> &SharedKnown {
        &self.known
    }
}

impl fmt::Debug for LiveRedactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveRedactor")
            .field("known", &self.known)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALUE: &str = "fake-known-value-0001";

    #[test]
    fn a_short_lived_growth_subscription_releases_its_consumer() {
        let known = SharedKnown::from_known(KnownSecrets::from_values([VALUE]));
        let count = Arc::new(AtomicU64::new(0));
        let weak = Arc::downgrade(&count);
        let subscription = known.subscribe_growth(move |snapshot| {
            count.fetch_add(1, Ordering::Relaxed);
            assert!(snapshot.matches(VALUE));
        });
        assert!(known.add(["another-fixture"]));
        assert_eq!(weak.upgrade().unwrap().load(Ordering::Relaxed), 2);
        drop(subscription);
        assert!(weak.upgrade().is_none());
        assert!(known.add(["one-more-fixture"]));
    }

    #[test]
    fn a_value_added_after_the_redactor_was_made_should_be_masked_by_the_next_call() {
        let known = SharedKnown::new();
        let live = LiveRedactor::new(Rules::empty(), known.clone(), Lang::En);
        assert_eq!(live.get().redact(VALUE).text, VALUE);

        assert!(known.add([VALUE]));

        assert_eq!(live.get().redact(VALUE).text, "‹secret: known-secret›");
    }

    #[test]
    fn adding_a_known_or_short_value_should_not_change_the_generation() {
        let known = SharedKnown::from_known(KnownSecrets::from_values([VALUE]));
        let before = known.generation();
        assert!(!known.add([VALUE, "abc"]));
        assert_eq!(known.generation(), before);
        assert_eq!(known.len(), 1);
    }

    #[test]
    fn a_watcher_should_be_called_once_per_growth_and_not_for_a_known_value() {
        use std::sync::atomic::AtomicUsize;

        let known = SharedKnown::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let reader = known.clone();
        known.on_change(move || {
            // The set is readable from the watcher: no lock is held.
            assert_eq!(reader.len(), seen.fetch_add(1, Ordering::SeqCst) + 1);
        });

        assert!(known.add([VALUE]));
        assert!(!known.add([VALUE]));
        assert!(known.add(["fake-known-value-0002"]));

        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn temporary_owners_and_a_permanent_owner_of_the_same_value_are_independent() {
        let shared = SharedKnown::new();
        let counts = Arc::new(Mutex::new(Vec::new()));
        let seen = counts.clone();
        let source = Arc::downgrade(&shared.inner);
        shared.on_change(move || {
            let inner = source.upgrade().unwrap();
            seen.lock().unwrap().push(SharedKnown { inner }.len());
        });
        assert!(shared.scope("").is_none());
        assert!(shared.scope("small").is_none());
        let first = shared.scope(VALUE).unwrap();
        let generation = shared.generation();
        let second = shared.scope(VALUE).unwrap();
        drop(first);
        assert_eq!(shared.generation(), generation);
        assert!(second.matches(VALUE));
        drop(second);
        assert!(shared.is_empty());
        let promoted = shared.scope(VALUE).unwrap();
        assert!(!shared.add([VALUE]));
        drop(promoted);
        assert_eq!(shared.len(), 1);
        assert_eq!(*counts.lock().unwrap(), vec![1, 0, 1]);
    }

    #[test]
    fn only_an_active_masking_pass_retains_a_retired_snapshot() {
        let shared = SharedKnown::new();
        let live = LiveRedactor::new(Rules::empty(), shared.clone(), Lang::En);
        let guard = shared.scope(VALUE).unwrap();
        let snapshot = Arc::downgrade(&shared.current());
        let pass = live.get();
        drop(guard);
        assert!(shared.is_empty());
        assert!(!pass.redact(VALUE).is_clean());
        drop(pass);
        // The idle LiveRedactor holds rules only, so the old matcher is freed.
        assert!(snapshot.upgrade().is_none());
    }

    #[test]
    fn debug_should_show_the_count_and_not_the_value() {
        let known = SharedKnown::from_known(KnownSecrets::from_values([VALUE]));
        let live = LiveRedactor::new(Rules::empty(), known.clone(), Lang::En);
        for text in [format!("{known:?}"), format!("{live:?}")] {
            assert!(!text.contains(VALUE), "{text}");
            assert!(text.contains("count: 1"), "{text}");
        }
    }
}
