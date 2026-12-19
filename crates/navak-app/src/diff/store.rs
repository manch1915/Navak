//! The diffs of the edit cards near the screen, and the work that makes
//! them.
//!
//! A card that draws asks [`DiffStore::observe`] for its diff. Small input
//! is compared on the spot; larger input becomes a [`DiffJob`] run on a
//! background thread, and the card shows a placeholder until the result is
//! applied. A diff is kept per row revision: a card drawn again does not
//! compare again. When a row leaves the rows kept near the screen
//! ([`DiffStore::retain`]), its diff goes and a comparison still running for
//! it is told to stop; a result for a row that changed or left is dropped.
//!
//! What the reader opened (folds, all lines, the plain text) is kept apart
//! and survives the diff being dropped and made again.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gpui_kit::{App, EntityId, SharedString};

use super::{DiffDoc, DiffError, DiffInput, Shown, compute};

/// One comparison runs at a time: one that left the screen cannot be
/// stopped inside the line pass, and several would pile up.
static GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
use crate::feed::EntryId;

/// What a card shows for its diff right now.
#[derive(Clone, Debug)]
pub enum DiffState {
    /// Being compared in the background.
    Pending,
    /// Compared.
    Ready {
        /// The diff.
        doc: Arc<DiffDoc>,
        /// Its rows with the reader's folds applied.
        shown: Arc<Vec<Shown>>,
    },
    /// Past the limits: not compared.
    TooLarge {
        /// Bytes of the input.
        bytes: usize,
        /// Lines of the input.
        lines: usize,
        /// The text of each hunk, to show instead.
        sides: Arc<[HunkText]>,
    },
}

/// The two texts of one hunk, as the plain view shows them.
#[derive(Clone, Debug)]
pub struct HunkText {
    /// The text replaced.
    pub old: SharedString,
    /// The text put in.
    pub new: SharedString,
    /// Line number of the old text's first line, when known.
    pub old_start: Option<usize>,
    /// Line number of the new text's first line, when known.
    pub new_start: Option<usize>,
}

/// The texts of `doc`'s hunks.
pub fn sides_of(doc: &DiffDoc) -> Vec<HunkText> {
    doc.hunks
        .iter()
        .map(|hunk| HunkText {
            old: hunk.old.text.clone(),
            new: hunk.new.text.clone(),
            old_start: hunk.old_start,
            new_start: hunk.new_start,
        })
        .collect()
}

fn sides_of_input(input: DiffInput) -> Arc<[HunkText]> {
    input
        .hunks
        .into_iter()
        .map(|hunk| HunkText {
            old: hunk.old.into(),
            new: hunk.new.into(),
            old_start: None,
            new_start: hunk.new_start,
        })
        .collect()
}

/// What the reader opened in one card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffUi {
    /// Folds opened, by index.
    pub open: HashSet<u32>,
    /// All rows shown, not the first ones only.
    pub all: bool,
    /// The plain text asked for instead of the diff.
    pub text: bool,
    version: u64,
}

#[derive(Debug)]
enum Held {
    Running(Arc<AtomicBool>),
    Ready {
        doc: Arc<DiffDoc>,
        /// The rows for a version of the reader's choices.
        shown: Option<(u64, Arc<Vec<Shown>>)>,
    },
    TooLarge {
        bytes: usize,
        lines: usize,
        sides: Arc<[HunkText]>,
    },
}

#[derive(Debug)]
struct Entry {
    revision: u32,
    generation: u64,
    held: Held,
}

/// A comparison to run off the interface thread.
#[derive(Debug)]
pub struct DiffJob {
    entry: EntryId,
    generation: u64,
    input: DiffInput,
    cancel: Arc<AtomicBool>,
}

impl DiffJob {
    /// Compares; stops early when the row left the screen meanwhile.
    pub fn run(self) -> DiffJobResult {
        DiffJobResult {
            entry: self.entry,
            generation: self.generation,
            result: compute(&self.input, &self.cancel),
        }
    }
}

/// What a [`DiffJob`] gave.
#[derive(Debug)]
pub struct DiffJobResult {
    entry: EntryId,
    generation: u64,
    result: Result<DiffDoc, DiffError>,
}

/// See the module documentation.
#[derive(Debug, Default)]
pub struct DiffStore {
    entries: HashMap<EntryId, Entry>,
    ui: HashMap<EntryId, DiffUi>,
    next_generation: u64,
    jobs: u64,
    computed_here: u64,
    cancelled: u64,
}

impl DiffStore {
    /// The diff of row `entry` at `revision`; `input` gives what to compare
    /// when there is nothing for this revision yet. Returns `None` when the
    /// row has nothing to compare, and a job to start when the comparison
    /// goes to the background.
    pub fn observe(
        &mut self,
        entry: EntryId,
        revision: u32,
        input: impl FnOnce() -> Option<DiffInput>,
    ) -> (Option<DiffState>, Option<DiffJob>) {
        let current = self
            .entries
            .get(&entry)
            .is_some_and(|held| held.revision == revision);
        let mut job = None;
        if !current {
            if let Some(old) = self.entries.remove(&entry) {
                stop(&old, &mut self.cancelled);
            }
            let Some(input) = input() else {
                return (None, None);
            };
            self.next_generation += 1;
            let generation = self.next_generation;
            let held = if let Some(DiffError::TooLarge { bytes, lines }) = input.too_large() {
                Held::TooLarge {
                    bytes,
                    lines,
                    sides: sides_of_input(input),
                }
            } else if super::in_frame(&input) {
                self.computed_here += 1;
                match compute(&input, &AtomicBool::new(false)) {
                    Ok(doc) => Held::Ready {
                        doc: Arc::new(doc),
                        shown: None,
                    },
                    Err(DiffError::TooLarge { bytes, lines }) => Held::TooLarge {
                        bytes,
                        lines,
                        sides: Arc::from([]),
                    },
                    // Nothing cancels a comparison made here.
                    Err(DiffError::Cancelled) => return (None, None),
                }
            } else {
                let cancel = Arc::new(AtomicBool::new(false));
                self.jobs += 1;
                job = Some(DiffJob {
                    entry,
                    generation,
                    input,
                    cancel: cancel.clone(),
                });
                Held::Running(cancel)
            };
            self.entries.insert(
                entry,
                Entry {
                    revision,
                    generation,
                    held,
                },
            );
        }
        (self.state(entry), job)
    }

    /// The state of `entry` as it stands, without starting anything.
    pub fn state(&mut self, entry: EntryId) -> Option<DiffState> {
        let version = self.ui.get(&entry).map_or(0, |ui| ui.version);
        let empty = DiffUi::default();
        let ui = self.ui.get(&entry).unwrap_or(&empty);
        let held = &mut self.entries.get_mut(&entry)?.held;
        Some(match held {
            Held::Running(_) => DiffState::Pending,
            Held::TooLarge {
                bytes,
                lines,
                sides,
            } => DiffState::TooLarge {
                bytes: *bytes,
                lines: *lines,
                sides: sides.clone(),
            },
            Held::Ready { doc, shown } => {
                let rows = match shown {
                    Some((at, rows)) if *at == version => rows.clone(),
                    _ => {
                        let rows = Arc::new(doc.shown(&ui.open));
                        *shown = Some((version, rows.clone()));
                        rows
                    }
                };
                DiffState::Ready {
                    doc: doc.clone(),
                    shown: rows,
                }
            }
        })
    }

    /// Lines added and removed in `entry`'s diff, once it is compared.
    pub fn counts(&self, entry: EntryId, revision: u32) -> Option<(usize, usize)> {
        let held = self.entries.get(&entry)?;
        match &held.held {
            Held::Ready { doc, .. } if held.revision == revision => Some((doc.added, doc.removed)),
            _ => None,
        }
    }

    /// Takes a job's result. A result for a row that changed or left is
    /// dropped; a cancelled one leaves nothing, so the row compares again
    /// when it comes back.
    pub fn apply(&mut self, result: DiffJobResult) {
        let Some(held) = self.entries.get_mut(&result.entry) else {
            return;
        };
        if held.generation != result.generation {
            return;
        }
        held.held = match result.result {
            Ok(doc) => Held::Ready {
                doc: Arc::new(doc),
                shown: None,
            },
            Err(DiffError::TooLarge { bytes, lines }) => Held::TooLarge {
                bytes,
                lines,
                sides: Arc::from([]),
            },
            Err(DiffError::Cancelled) => {
                self.entries.remove(&result.entry);
                return;
            }
        };
    }

    /// Keeps the diffs of the rows `keep` says yes to; the comparisons of
    /// the others are told to stop.
    pub fn retain(&mut self, mut keep: impl FnMut(EntryId) -> bool) {
        let cancelled = &mut self.cancelled;
        self.entries.retain(|&entry, held| {
            let kept = keep(entry);
            if !kept {
                stop(held, cancelled);
            }
            kept
        });
    }

    /// Drops everything: another session.
    pub fn clear(&mut self) {
        for held in self.entries.values() {
            stop(held, &mut self.cancelled);
        }
        self.entries.clear();
        self.ui.clear();
    }

    /// What the reader opened in `entry`.
    pub fn ui(&self, entry: EntryId) -> DiffUi {
        self.ui.get(&entry).cloned().unwrap_or_default()
    }

    fn ui_mut(&mut self, entry: EntryId) -> &mut DiffUi {
        let ui = self.ui.entry(entry).or_default();
        ui.version += 1;
        ui
    }

    /// Opens or closes fold `fold` of `entry`.
    pub fn toggle_fold(&mut self, entry: EntryId, fold: u32) {
        let ui = self.ui_mut(entry);
        if !ui.open.remove(&fold) {
            ui.open.insert(fold);
        }
    }

    /// Shows all rows of `entry`, or the first ones again.
    pub fn toggle_all(&mut self, entry: EntryId) {
        let ui = self.ui_mut(entry);
        ui.all = !ui.all;
    }

    /// Shows the plain text of `entry` instead of the diff, or back.
    pub fn toggle_text(&mut self, entry: EntryId) {
        let ui = self.ui_mut(entry);
        ui.text = !ui.text;
    }

    /// Bytes the diffs held take, roughly: for measurements.
    pub fn held_bytes(&self) -> usize {
        self.entries
            .values()
            .map(|entry| match &entry.held {
                Held::Running(_) => 0,
                Held::Ready { doc, shown } => {
                    doc.held_bytes()
                        + shown
                            .as_ref()
                            .map_or(0, |(_, rows)| size_of_val(rows.as_slice()))
                }
                Held::TooLarge { sides, .. } => sides
                    .iter()
                    .map(|side| side.old.len() + side.new.len())
                    .sum(),
            })
            .sum()
    }

    /// Diffs held.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no diff is held.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Background comparisons started, comparisons made in the frame and
    /// comparisons told to stop: for tests and measurements.
    pub fn counters(&self) -> (u64, u64, u64) {
        (self.jobs, self.computed_here, self.cancelled)
    }
}

fn stop(entry: &Entry, cancelled: &mut u64) {
    if let Held::Running(flag) = &entry.held {
        flag.store(true, Ordering::Relaxed);
        *cancelled += 1;
    }
}

/// The store shared by the cards that draw diffs and the tasks that make
/// them, and the view to redraw when one is ready.
#[derive(Clone)]
pub struct DiffShared {
    store: Arc<Mutex<DiffStore>>,
    view: EntityId,
}

impl DiffShared {
    /// A store for the cards of view `view`.
    pub fn new(view: EntityId) -> Self {
        Self {
            store: Arc::default(),
            view,
        }
    }

    /// The store, locked. Nothing panics while holding it, but a poisoned
    /// lock still holds usable data.
    pub fn lock(&self) -> MutexGuard<'_, DiffStore> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`DiffStore::observe`], starting the background work it asks for.
    pub fn observe(
        &self,
        entry: EntryId,
        revision: u32,
        input: impl FnOnce() -> Option<DiffInput>,
        cx: &mut App,
    ) -> Option<DiffState> {
        let (state, job) = self.lock().observe(entry, revision, input);
        if let Some(job) = job {
            let store = self.store.clone();
            let view = self.view;
            let executor = cx.background_executor().clone();
            cx.spawn(async move |cx| {
                let permit = GATE.acquire().await;
                let result = executor.spawn(async move { job.run() }).await;
                drop(permit);
                store
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .apply(result);
                cx.update(|cx| cx.notify(view));
            })
            .detach();
        }
        state
    }

    /// Runs `change` on the store and redraws the view.
    pub fn change(&self, change: impl FnOnce(&mut DiffStore), cx: &mut App) {
        change(&mut self.lock());
        cx.notify(self.view);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::HunkInput;

    fn input(lines: usize) -> DiffInput {
        let old: String = (0..lines).map(|n| format!("line {n}\n")).collect();
        let new = old.replacen("line 1\n", "line one\n", 1);
        DiffInput {
            hunks: vec![HunkInput {
                old,
                new,
                new_start: None,
            }],
        }
    }

    #[test]
    fn a_small_diff_is_made_in_the_frame_and_kept_per_revision() {
        let mut store = DiffStore::default();
        let entry = EntryId(1);
        for _ in 0..3 {
            let (state, job) = store.observe(entry, 1, || Some(input(10)));
            assert!(job.is_none());
            assert!(matches!(state, Some(DiffState::Ready { .. })));
        }
        assert_eq!(store.counters(), (0, 1, 0));
        assert_eq!(store.counts(entry, 1), Some((1, 1)));
        // The row changed: compared again.
        store.observe(entry, 2, || Some(input(10)));
        assert_eq!(store.counters().1, 2);
    }

    #[test]
    fn a_large_diff_goes_to_the_background_and_lands_once() {
        let mut store = DiffStore::default();
        let entry = EntryId(1);
        let (state, job) = store.observe(entry, 1, || Some(input(5000)));
        assert!(matches!(state, Some(DiffState::Pending)));
        let Some(job) = job else {
            panic!("a large diff needs a job");
        };
        // Drawn again while it runs: no second job.
        let (_, again) = store.observe(entry, 1, || Some(input(5000)));
        assert!(again.is_none());
        store.apply(job.run());
        assert!(matches!(store.state(entry), Some(DiffState::Ready { .. })));
    }

    #[test]
    fn a_row_leaving_the_screen_stops_its_comparison_and_drops_the_result() {
        let mut store = DiffStore::default();
        let entry = EntryId(1);
        let (_, job) = store.observe(entry, 1, || Some(input(5000)));
        let Some(job) = job else {
            panic!("a large diff needs a job");
        };
        let flag = job.cancel.clone();
        store.retain(|_| false);
        assert!(flag.load(Ordering::Relaxed), "the job is told to stop");
        let result = job.run();
        assert!(matches!(result.result, Err(DiffError::Cancelled)));
        store.apply(result);
        assert!(store.is_empty());
        assert_eq!(store.counters().2, 1);
    }

    #[test]
    fn a_result_for_an_older_revision_is_dropped() {
        let mut store = DiffStore::default();
        let entry = EntryId(1);
        let (_, old_job) = store.observe(entry, 1, || Some(input(5000)));
        let (_, new_job) = store.observe(entry, 2, || Some(input(6000)));
        let (Some(old_job), Some(new_job)) = (old_job, new_job) else {
            panic!("both revisions need a job");
        };
        assert!(old_job.cancel.load(Ordering::Relaxed));
        // The old job ran to the end anyway: its result does not land.
        let stale = DiffJobResult {
            entry,
            generation: old_job.generation,
            result: compute(&old_job.input, &AtomicBool::new(false)),
        };
        store.apply(stale);
        assert!(matches!(store.state(entry), Some(DiffState::Pending)));
        store.apply(new_job.run());
        assert!(matches!(store.state(entry), Some(DiffState::Ready { .. })));
    }

    #[test]
    fn a_worst_case_input_under_the_old_inline_size_is_not_compared_in_the_frame() {
        // 3,900 short lines replaced by as many different ones: 15,600
        // bytes, and the slowest kind of input for the line comparison.
        let letter = |base: u8, n: usize| char::from(base + (n % 13) as u8);
        let old: String = (0..3900)
            .map(|n| format!("{}\n", letter(b'a', n)))
            .collect();
        let new: String = (0..3900)
            .map(|n| format!("{}\n", letter(b'n', n * 7)))
            .collect();
        let mut store = DiffStore::default();
        let (state, job) = store.observe(EntryId(1), 1, || {
            Some(DiffInput {
                hunks: vec![HunkInput {
                    old: old.clone(),
                    new: new.clone(),
                    new_start: None,
                }],
            })
        });
        assert!(job.is_some(), "compared in the background");
        assert!(matches!(state, Some(DiffState::Pending)));
    }

    #[test]
    fn the_largest_input_compared_in_the_frame_takes_a_small_part_of_it() {
        // The worst shape the frame accepts: every line differs.
        let lines = crate::diff::SYNC_LINES / 2;
        let bytes = crate::diff::SYNC_BYTES / 2 / lines;
        let side = |fill: &str| -> String {
            (0..lines)
                .map(|n| format!("{}{n:04}\n", fill.repeat(bytes.saturating_sub(5))))
                .collect()
        };
        let (old, new) = (side("a"), side("b"));
        let input = DiffInput {
            hunks: vec![HunkInput {
                old,
                new,
                new_start: None,
            }],
        };
        assert!(crate::diff::in_frame(&input));
        let started = std::time::Instant::now();
        for _ in 0..10 {
            let _ = compute(&input, &AtomicBool::new(false));
        }
        let each = started.elapsed() / 10;
        // A debug build; release is several times faster.
        assert!(each < std::time::Duration::from_millis(4), "{each:?}");
    }

    #[test]
    fn input_past_the_limit_is_never_compared() {
        let mut store = DiffStore::default();
        let big = "x\n".repeat(crate::diff::MAX_INPUT_LINES);
        let (state, job) = store.observe(EntryId(1), 1, || {
            Some(DiffInput {
                hunks: vec![HunkInput {
                    old: big.clone(),
                    new: big.clone(),
                    new_start: None,
                }],
            })
        });
        assert!(job.is_none());
        // The text stays reachable: both sides are kept for the plain view.
        match state {
            Some(DiffState::TooLarge { sides, .. }) => {
                assert_eq!(sides.len(), 1);
                assert!(sides[0].old.starts_with("x\n") && sides[0].new.starts_with("x\n"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn opened_folds_survive_the_diff_being_made_again() {
        let mut store = DiffStore::default();
        let entry = EntryId(1);
        let (_, job) = store.observe(entry, 1, || Some(input(200)));
        if let Some(job) = job {
            store.apply(job.run());
        }
        let closed = match store.state(entry) {
            Some(DiffState::Ready { shown, .. }) => shown.len(),
            _ => 0,
        };
        store.toggle_fold(entry, 0);
        store.retain(|_| false);
        let (_, job) = store.observe(entry, 1, || Some(input(200)));
        if let Some(job) = job {
            store.apply(job.run());
        }
        let open = match store.state(entry) {
            Some(DiffState::Ready { shown, .. }) => shown.len(),
            _ => 0,
        };
        assert!(open > closed, "{open} > {closed}");
    }
}
