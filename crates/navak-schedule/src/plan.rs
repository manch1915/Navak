//! One scheduler tick: which tasks to start, queue or skip, as a pure function of the
//! tasks, their state and the current time.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};

use crate::schedule::Schedule;

/// Most skipped start times counted one by one in a single [`Skipped`] group; past this
/// the count stops and [`Skipped::capped`] is set. A task due every minute after ten days
/// of sleep would otherwise cost fourteen thousand searches in one tick.
pub const MISSED_COUNT_CAP: u32 = 1000;

/// Identifies a task; the caller's own key, for example a database row id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(pub u64);

/// What to do when a task comes due while its previous run is still going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OverlapPolicy {
    /// Skip the new start time and record why.
    #[default]
    Skip,
    /// Keep one start time waiting and start it when the running one ends; further start
    /// times while one is waiting are skipped.
    QueueOne,
}

/// A scheduled task as the planner sees it.
#[derive(Debug, Clone)]
pub struct Task {
    /// The task's key.
    pub id: TaskId,
    /// When it is due.
    pub schedule: Schedule,
    /// What to do on overlap.
    pub overlap: OverlapPolicy,
    /// A disabled task produces no decisions; its cursor still moves, so enabling it again
    /// does not catch up the time it spent disabled.
    pub enabled: bool,
}

/// What the planner remembers about one task between ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskState {
    /// Every start time at or before this instant has been handled (started, queued or
    /// skipped). It never moves back, which is what keeps a clock set back from
    /// repeating a start time that already ran.
    pub last_seen: Timestamp,
    /// A run of this task is in progress.
    pub running: bool,
    /// The start time waiting behind the running one, under [`OverlapPolicy::QueueOne`].
    pub queued: Option<Timestamp>,
}

impl TaskState {
    /// State of a task created at `created_at`: nothing before that instant is due.
    pub fn new(created_at: Timestamp) -> Self {
        Self {
            last_seen: created_at,
            running: false,
            queued: None,
        }
    }

    /// Marks the running run as finished; call when the engine reports the end of a run.
    pub fn finish_run(&mut self) {
        self.running = false;
    }
}

/// State of every task, keyed by id. A task missing from the map counts as created at
/// the tick that first sees it.
pub type SchedulerState = BTreeMap<TaskId, TaskState>;

/// Settings of the planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanConfig {
    /// How far back a missed start time may be caught up. Default 7 days, as in Claude
    /// Desktop's scheduled tasks.
    pub catch_up_window: SignedDuration,
    /// How late a start may be and still count as on time rather than caught up. Covers a
    /// tick that runs a little after the minute. Default 2 minutes.
    pub on_time_grace: SignedDuration,
}

impl Default for PlanConfig {
    fn default() -> Self {
        Self {
            catch_up_window: SignedDuration::from_hours(7 * 24),
            on_time_grace: SignedDuration::from_mins(2),
        }
    }
}

/// One thing the caller should do for one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Start a run for the start time `slot`.
    Start {
        /// The task.
        task: TaskId,
        /// The scheduled start time this run stands for.
        slot: Timestamp,
        /// Why it starts now.
        kind: StartKind,
    },
    /// The previous run is still going; keep `slot` waiting behind it.
    Queue {
        /// The task.
        task: TaskId,
        /// The scheduled start time that waits.
        slot: Timestamp,
    },
    /// Record start times that will not run.
    Skip {
        /// The task.
        task: TaskId,
        /// Which start times.
        skipped: Skipped,
        /// Why.
        reason: SkipReason,
    },
}

/// Why a run starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartKind {
    /// Its start time has just come.
    OnTime,
    /// Its start time passed while Navak was not ticking (computer asleep, engine off,
    /// clock moved forward) and is within the catch-up window.
    CatchUp,
    /// It waited behind a run that has now finished.
    FromQueue,
}

/// A group of start times that will not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Skipped {
    /// The earliest of them.
    pub first: Timestamp,
    /// The latest of them.
    pub last: Timestamp,
    /// How many; stops at [`MISSED_COUNT_CAP`].
    pub count: u32,
    /// The count reached [`MISSED_COUNT_CAP`] and there may be more.
    pub capped: bool,
}

impl Skipped {
    fn one(slot: Timestamp) -> Self {
        Self {
            first: slot,
            last: slot,
            count: 1,
            capped: false,
        }
    }
}

/// Why start times will not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkipReason {
    /// They passed while Navak was not ticking; only the latest missed start time is
    /// caught up, these are older.
    Missed,
    /// They passed while Navak was not ticking and even the latest is older than the
    /// catch-up window, so nothing is caught up.
    OutsideCatchUpWindow,
    /// A later start time runs instead: several came due within one tick, or a waiting
    /// start time was overtaken by a newer one.
    Superseded,
    /// The previous run is still going and the task skips on overlap.
    PreviousRunActive,
    /// The previous run is still going and another start time is already waiting.
    AlreadyQueued,
}

/// Plans ticks with a given [`PlanConfig`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Planner {
    /// The settings.
    pub config: PlanConfig,
}

/// [`Planner::plan`] with the default settings.
pub fn plan(tasks: &[Task], state: &SchedulerState, now: Timestamp) -> Vec<Decision> {
    Planner::default().plan(tasks, state, now)
}

/// [`Planner::apply`] with the default settings.
pub fn apply(
    tasks: &[Task],
    state: &SchedulerState,
    decisions: &[Decision],
    now: Timestamp,
) -> SchedulerState {
    Planner::default().apply(tasks, state, decisions, now)
}

impl Planner {
    /// Decides what to do at `now`. Deterministic and free of side effects: the same
    /// input always gives the same decisions, in task order.
    ///
    /// At most one run is started per task per tick. When start times passed while
    /// Navak was not ticking, the latest of them within the catch-up window starts as a
    /// [`StartKind::CatchUp`] and the rest are skipped as [`SkipReason::Missed`]; when
    /// even the latest is older than the window, all are skipped as
    /// [`SkipReason::OutsideCatchUpWindow`]. A clock set back (`now` before
    /// [`TaskState::last_seen`]) yields no start times at all, and a clock set forward is
    /// handled like sleep.
    pub fn plan(&self, tasks: &[Task], state: &SchedulerState, now: Timestamp) -> Vec<Decision> {
        let mut out = Vec::new();
        for task in tasks {
            let st = state.get(&task.id).copied().unwrap_or(TaskState::new(now));
            if task.enabled {
                self.plan_task(task, &st, now, &mut out);
            }
        }
        out
    }

    fn plan_task(&self, task: &Task, st: &TaskState, now: Timestamp, out: &mut Vec<Decision>) {
        let id = task.id;
        let latest = task
            .schedule
            .latest_at_or_before(now)
            .filter(|l| *l > st.last_seen);
        let Some(latest) = latest else {
            if !st.running
                && let Some(slot) = st.queued
            {
                out.push(Decision::Start {
                    task: id,
                    slot,
                    kind: StartKind::FromQueue,
                });
            }
            return;
        };

        let age = now.duration_since(latest);
        let older = older_slots(&task.schedule, st.last_seen, latest);

        if age > self.config.catch_up_window {
            let skipped = match older {
                Some(o) => Skipped {
                    first: o.first,
                    last: latest,
                    count: o.count.saturating_add(1).min(MISSED_COUNT_CAP),
                    capped: o.capped,
                },
                None => Skipped::one(latest),
            };
            out.push(Decision::Skip {
                task: id,
                skipped,
                reason: SkipReason::OutsideCatchUpWindow,
            });
            if !st.running
                && let Some(slot) = st.queued
            {
                out.push(Decision::Start {
                    task: id,
                    slot,
                    kind: StartKind::FromQueue,
                });
            }
            return;
        }

        if let Some(o) = older {
            let reason = if now.duration_since(o.first) > self.config.on_time_grace {
                SkipReason::Missed
            } else {
                SkipReason::Superseded
            };
            out.push(Decision::Skip {
                task: id,
                skipped: o,
                reason,
            });
        }

        let kind = if age <= self.config.on_time_grace {
            StartKind::OnTime
        } else {
            StartKind::CatchUp
        };

        if st.running {
            match (task.overlap, st.queued) {
                (OverlapPolicy::QueueOne, None) => out.push(Decision::Queue {
                    task: id,
                    slot: latest,
                }),
                (OverlapPolicy::QueueOne, Some(_)) => out.push(Decision::Skip {
                    task: id,
                    skipped: Skipped::one(latest),
                    reason: SkipReason::AlreadyQueued,
                }),
                (OverlapPolicy::Skip, _) => out.push(Decision::Skip {
                    task: id,
                    skipped: Skipped::one(latest),
                    reason: SkipReason::PreviousRunActive,
                }),
            }
            return;
        }

        if let Some(queued) = st.queued {
            out.push(Decision::Skip {
                task: id,
                skipped: Skipped::one(queued),
                reason: SkipReason::Superseded,
            });
        }
        out.push(Decision::Start {
            task: id,
            slot: latest,
            kind,
        });
    }

    /// The state after the caller has carried out `decisions` at `now`: every task's
    /// cursor moves to `now` (never back), started tasks are running, queued start times
    /// wait. Ends of runs are reported separately with [`TaskState::finish_run`].
    pub fn apply(
        &self,
        tasks: &[Task],
        state: &SchedulerState,
        decisions: &[Decision],
        now: Timestamp,
    ) -> SchedulerState {
        let mut next = SchedulerState::new();
        for task in tasks {
            let mut st = state.get(&task.id).copied().unwrap_or(TaskState::new(now));
            if now > st.last_seen {
                st.last_seen = now;
            }
            next.insert(task.id, st);
        }
        for decision in decisions {
            match *decision {
                Decision::Start { task, .. } => {
                    if let Some(st) = next.get_mut(&task) {
                        st.running = true;
                        st.queued = None;
                    }
                }
                Decision::Queue { task, slot } => {
                    if let Some(st) = next.get_mut(&task) {
                        st.queued = Some(slot);
                    }
                }
                Decision::Skip { .. } => {}
            }
        }
        next
    }
}

/// Start times in `(after, before)`, grouped; `None` when there are none.
fn older_slots(schedule: &Schedule, after: Timestamp, before: Timestamp) -> Option<Skipped> {
    let mut iter = schedule
        .due_between(after, before)
        .take_while(|s| *s < before);
    let first = iter.next()?;
    let mut last = first;
    let mut count = 1u32;
    let mut capped = false;
    for slot in iter {
        if count >= MISSED_COUNT_CAP {
            capped = true;
            break;
        }
        last = slot;
        count += 1;
    }
    if capped {
        let end = before
            .checked_sub(SignedDuration::from_secs(1))
            .ok()
            .and_then(|t| schedule.latest_at_or_before(t));
        if let Some(end) = end {
            last = end;
        }
    }
    Some(Skipped {
        first,
        last,
        count,
        capped,
    })
}
