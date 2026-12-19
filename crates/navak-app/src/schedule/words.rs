//! What the panel says, without GPUI: tasks, runs, times, problems and the
//! notes of Claude Desktop's tasks in the window's language.

use jiff::tz::TimeZone;
use navak_core::model::Timestamp;
use navak_ipc::{
    ImportCandidateView, ImportScheduleSource, RunReason, RunStatus, ScheduleRun, ScheduleTaskView,
};
use navak_schedule::Lang;

use super::form::{CronPreview, FieldProblem};
use super::strings::{NOTES, SKIPS, ScheduleStrings};
use super::{Notice, Problem, ScheduleRefusal};
use crate::engine::ActionError;
use crate::i18n::Strings;
use crate::outbox::visible;

/// Reasons with words, in the order of [`ScheduleStrings::reasons`].
pub const REASONS: [RunReason; 16] = [
    RunReason::OnTime,
    RunReason::CatchUp,
    RunReason::Manual,
    RunReason::Missed,
    RunReason::OutsideCatchUpWindow,
    RunReason::Superseded,
    RunReason::PreviousRunActive,
    RunReason::StartFailed,
    RunReason::TimeBudget,
    RunReason::TurnBudget,
    RunReason::EngineStopped,
    RunReason::UserInterrupted,
    RunReason::SessionDeleted,
    RunReason::TurnFailed,
    RunReason::LimitBudget,
    RunReason::ProviderUnavailable,
];

/// A run's status in words, with a mark so it reads without colour.
pub fn status_text(s: &ScheduleStrings, status: RunStatus) -> &'static str {
    let at = match status {
        RunStatus::Running => 0,
        RunStatus::Done => 1,
        RunStatus::Failed => 2,
        RunStatus::Skipped => 3,
        RunStatus::Overlapped => 4,
        RunStatus::Interrupted => 5,
        RunStatus::Other => 6,
    };
    s.statuses[at]
}

/// A run's reason in words; one of a later engine reads as such.
pub fn reason_text(s: &ScheduleStrings, reason: RunReason) -> &'static str {
    let at = REASONS
        .iter()
        .position(|known| *known == reason)
        .unwrap_or(REASONS.len());
    s.reasons[at]
}

/// A moment in this computer's time: today, tomorrow and yesterday by
/// name, other days by date.
pub fn local_time(s: &ScheduleStrings, at: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let (Ok(at), Ok(now)) = (
        jiff::Timestamp::from_millisecond(at),
        jiff::Timestamp::from_millisecond(now),
    ) else {
        return String::from("—");
    };
    let at = tz.to_datetime(at);
    let now = tz.to_datetime(now);
    let time = format!("{:02}:{:02}", at.hour(), at.minute());
    let day = at.date();
    let today = now.date();
    if day == today {
        return s.today.replace("{time}", &time);
    }
    if today.tomorrow().is_ok_and(|d| d == day) {
        return s.tomorrow.replace("{time}", &time);
    }
    if today.yesterday().is_ok_and(|d| d == day) {
        return s.yesterday.replace("{time}", &time);
    }
    if day.year() == today.year() {
        format!("{:02}.{:02} {time}", day.day(), day.month())
    } else {
        format!("{:02}.{:02}.{} {time}", day.day(), day.month(), day.year())
    }
}

/// A task's schedule in words: the engine's in the window's language, else
/// the expression itself, else "by hand only".
pub fn schedule_text(s: &ScheduleStrings, view: &ScheduleTaskView) -> String {
    if let Some(when) = &view.when {
        let words = match s.lang {
            Lang::Ru => &when.ru,
            Lang::En => &when.en,
        };
        return visible(words);
    }
    match &view.task.cron {
        Some(cron) => visible(cron),
        None => s.no_schedule.to_owned(),
    }
}

/// When a task starts next, or why it does not.
pub fn next_text(
    s: &ScheduleStrings,
    view: &ScheduleTaskView,
    now: Timestamp,
    tz: &TimeZone,
) -> String {
    match view.next_run_at {
        Some(next) if view.task.enabled => {
            s.next_run.replace("{time}", &local_time(s, next, now, tz))
        }
        _ => s.no_next.to_owned(),
    }
}

/// The state of a task: on, off, or a run going.
pub fn state_text(s: &ScheduleStrings, view: &ScheduleTaskView) -> &'static str {
    if view.running {
        s.running
    } else if view.task.enabled {
        s.on
    } else {
        s.off
    }
}

/// One run in a line: when, what became of it, why.
pub fn run_line(s: &ScheduleStrings, run: &ScheduleRun, now: Timestamp, tz: &TimeZone) -> String {
    let when = match run.last_slot.filter(|_| run.slot_count > 1) {
        Some(last) => s
            .run_slots
            .replace("{n}", &run.slot_count.to_string())
            .replace("{first}", &local_time(s, run.slot, now, tz))
            .replace("{last}", &local_time(s, last, now, tz)),
        None => local_time(s, run.slot, now, tz),
    };
    format!(
        "{when} · {} · {}",
        status_text(s, run.status),
        reason_text(s, run.reason)
    )
}

/// The last run of a task in a short line, or "never ran".
pub fn last_run_text(
    s: &ScheduleStrings,
    run: Option<&ScheduleRun>,
    now: Timestamp,
    tz: &TimeZone,
) -> String {
    match run {
        Some(run) => format!(
            "{} · {}",
            status_text(s, run.status),
            local_time(s, run.slot, now, tz)
        ),
        None => s.never_ran.to_owned(),
    }
}

/// The budget of a task in words.
pub fn budget_text(s: &ScheduleStrings, secs: Option<u32>, turns: Option<u32>) -> String {
    let mut parts = Vec::new();
    if let Some(secs) = secs {
        parts.push(
            s.budget_minutes
                .replace("{n}", &secs.div_ceil(60).to_string()),
        );
    }
    if let Some(turns) = turns {
        parts.push(s.budget_turns.replace("{n}", &turns.to_string()));
    }
    if parts.is_empty() {
        s.budget_none.to_owned()
    } else {
        parts.join(" · ")
    }
}

/// What is wrong with a field, in words.
pub fn field_problem_text(s: &ScheduleStrings, problem: &FieldProblem) -> String {
    match problem {
        FieldProblem::Empty => s.p_empty.to_owned(),
        FieldProblem::TooLong(n) => s.p_too_long.replace("{n}", &n.to_string()),
        FieldProblem::CronFields(n) => s.p_cron_fields.replace("{n}", &n.to_string()),
        FieldProblem::CronInvalid(why) => s.p_cron_invalid.replace("{why}", &visible(why)),
        FieldProblem::TimeZone(zone) => s.p_time_zone.replace("{zone}", &visible(zone)),
        FieldProblem::NotAbsolute => s.p_not_absolute.to_owned(),
        FieldProblem::NotNumber => s.p_not_number.to_owned(),
        FieldProblem::OutOfRange { min, max } => s
            .p_out_of_range
            .replace("{min}", &min.to_string())
            .replace("{max}", &max.to_string()),
        FieldProblem::NeededToEnable => s.p_needed.to_owned(),
        FieldProblem::Limit(why) => s.p_limit.replace("{why}", &visible(why)),
    }
}

/// The schedule field read back: words and the next start, or the problem.
pub fn preview_text(
    s: &ScheduleStrings,
    preview: &CronPreview,
    now: Timestamp,
    tz: &TimeZone,
) -> (String, bool) {
    match preview {
        CronPreview::Empty => (s.cron_empty.to_owned(), false),
        CronPreview::Valid { words, next } => {
            let next = match next {
                Some(next) => s
                    .cron_next
                    .replace("{time}", &local_time(s, *next, now, tz)),
                None => s.cron_never.to_owned(),
            };
            (format!("{} · {next}", visible(words)), false)
        }
        CronPreview::Invalid(problem) => (field_problem_text(s, problem), true),
    }
}

/// What went wrong, in words.
pub fn problem_text(strings: &Strings, problem: &Problem) -> String {
    let s = &strings.schedule;
    match problem {
        Problem::Refused(refusal) => match refusal {
            ScheduleRefusal::Unsupported => s.err_unsupported.to_owned(),
            ScheduleRefusal::Gone => s.err_gone.to_owned(),
            ScheduleRefusal::Busy => s.err_busy.to_owned(),
            ScheduleRefusal::Limit => s.err_limit.to_owned(),
            ScheduleRefusal::Refused(why) => s.err_refused.replace("{why}", why),
        },
        Problem::Failed(ActionError::Unknown) => s.err_unsure.to_owned(),
        Problem::Failed(error) => s.err_failed.replace(
            "{reason}",
            crate::side_panel::view::reason(&strings.panels, *error),
        ),
    }
}

/// What went right, in words.
pub fn notice_text(s: &ScheduleStrings, notice: &Notice) -> String {
    match notice {
        Notice::Saved => s.saved.to_owned(),
        Notice::Deleted => s.deleted.to_owned(),
        Notice::Started => s.started.to_owned(),
        Notice::Imported {
            created,
            already,
            refused,
        } => {
            let mut parts = vec![s.imported.replace("{n}", &created.to_string())];
            if *already > 0 {
                parts.push(s.imported_already.replace("{n}", &already.to_string()));
            }
            if *refused > 0 {
                parts.push(s.imported_refused.replace("{n}", &refused.to_string()));
            }
            parts.join(" · ")
        }
    }
}

/// A note of a Claude Desktop task in words; one this build does not know
/// shows its name.
pub fn note_text(s: &ScheduleStrings, note: &str) -> String {
    match NOTES.iter().position(|known| *known == note) {
        Some(at) => s.notes[at].to_owned(),
        None => s.note_other.replace("{note}", &visible(note)),
    }
}

/// Why a folder was not read, in words.
pub fn skip_text(s: &ScheduleStrings, reason: &str) -> String {
    match SKIPS.iter().position(|known| *known == reason) {
        Some(at) => s.skips[at].to_owned(),
        None => s.skip_other.replace("{reason}", &visible(reason)),
    }
}

/// Where the schedules of Claude Desktop's tasks came from.
pub fn source_text(s: &ScheduleStrings, source: ImportScheduleSource) -> &'static str {
    match source {
        ImportScheduleSource::NotFound => s.import_sources[0],
        ImportScheduleSource::Undocumented => s.import_sources[1],
        ImportScheduleSource::Other => s.import_sources[2],
    }
}

/// A candidate's schedule in words, read in `time_zone`; the expression as
/// is when it cannot be read, a missing one as the note says.
pub fn candidate_schedule(
    s: &ScheduleStrings,
    candidate: &ImportCandidateView,
    time_zone: &str,
) -> String {
    match &candidate.cron {
        Some(cron) => match super::form::parse_cron(cron, time_zone) {
            Ok(schedule) => schedule.describe(s.lang),
            Err(_) => visible(cron),
        },
        None => note_text(s, "schedule_not_found"),
    }
}

/// The marks of a candidate after its name: moved before, needs setting
/// up, was on, then every note.
pub fn candidate_marks(s: &ScheduleStrings, candidate: &ImportCandidateView) -> Vec<String> {
    let mut marks = Vec::new();
    if candidate.already_imported {
        marks.push(s.already_imported.to_owned());
    }
    if candidate.needs_manual_setup {
        marks.push(s.needs_setup.to_owned());
    }
    if candidate.enabled_in_desktop {
        marks.push(s.was_enabled.to_owned());
    }
    marks.extend(candidate.notes.iter().map(|note| note_text(s, note)));
    marks
}
