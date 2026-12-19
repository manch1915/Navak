//! Deciding which scheduled agent tasks to start and when.
//!
//! This crate holds the rules only: no input or output, no clock of its own, no async.
//! Time and time zones come in as arguments, so every rule is tested on made-up clocks.
//! Tables, the engine's tick and the window are built on top of it elsewhere.
//!
//! - [`Schedule`]: a five-field cron expression in the task's IANA time zone, with an
//!   optional window of allowed start times, a description for people in Russian or
//!   English ([`Schedule::describe`]), [`Schedule::next_after`] and
//!   [`Schedule::due_between`]. Daylight saving changes give exactly one run for a fixed
//!   wall clock time that vanishes or repeats.
//! - [`Planner::plan`]: one tick. For each task it decides to start, catch up, queue or
//!   skip with a reason, as a pure function of the tasks, their [`TaskState`] and `now`.
//!   After sleep or with the engine off, at most one missed start time per task is
//!   caught up within a window (7 days by default); a clock set back never repeats a
//!   start time that already ran.
//! - [`RunBudget::check`]: whether a running task may go on, given its time, turns and
//!   share of the subscription limit as counted by the caller.
//! - [`import`]: the one part that reads files. It reads Claude Desktop's scheduled tasks
//!   (and, when found, its undocumented record of their schedules) so they can be offered
//!   for moving to Navak, and turns them into Navak tasks.
//!
//! ```
//! use jiff::Timestamp;
//! use navak_schedule::{Decision, Lang, OverlapPolicy, Schedule, StartKind, Task, TaskId,
//!     TaskState, SchedulerState, plan};
//!
//! let schedule = Schedule::parse("0 9 * * 1-5", "Asia/Yerevan")?;
//! assert_eq!(schedule.describe(Lang::Ru), "каждый будний день в 09:00");
//!
//! let task = Task { id: TaskId(1), schedule, overlap: OverlapPolicy::Skip, enabled: true };
//! let mut state = SchedulerState::new();
//! state.insert(TaskId(1), TaskState::new("2026-12-07T04:00:00Z".parse()?));
//!
//! // Monday 09:00:30 in Yerevan (UTC+4).
//! let now: Timestamp = "2026-12-07T05:00:30Z".parse()?;
//! let decisions = plan(&[task], &state, now);
//! assert_eq!(decisions, vec![Decision::Start {
//!     task: TaskId(1),
//!     slot: "2026-12-07T05:00:00Z".parse()?,
//!     kind: StartKind::OnTime,
//! }]);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod budget;
mod describe;
mod error;
pub mod import;
mod import_desktop;
mod import_frontmatter;
mod plan;
mod schedule;

/// The time types of the public API, re-exported so callers use the same `jiff` version.
pub use jiff::{SignedDuration, Timestamp};

pub use budget::{BudgetExceeded, BudgetVerdict, RunBudget, RunCounters};
pub use describe::Lang;
pub use error::ScheduleError;
pub use plan::{
    Decision, MISSED_COUNT_CAP, OverlapPolicy, PlanConfig, Planner, SchedulerState, SkipReason,
    Skipped, StartKind, Task, TaskId, TaskState, apply, plan,
};
pub use schedule::{DueBetween, Schedule};
