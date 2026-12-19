//! `navak schedule`: tasks that run on a schedule, for checking the engine's `schedule.*`
//! methods by hand.
//!
//! `import` shows Claude Desktop's tasks first and imports only with `--yes`; imported
//! tasks come in switched off.

use std::fmt::Write as _;
use std::io::Read as _;
use std::process::ExitCode;

use anyhow::bail;
use navak_core::model::{AgentKind, Timestamp};
use navak_ipc::{
    Client, ImportSchedule, ScheduleImportPreview, ScheduleRun, ScheduleRunsQuery,
    ScheduleTaskView, TaskDraft,
};

use crate::args::{ScheduleAction, ScheduleAddArgs};
use crate::commands::print_json;
use crate::format::table;

/// `navak schedule ...`.
pub(crate) async fn schedule(client: &Client, action: ScheduleAction) -> anyhow::Result<ExitCode> {
    match action {
        ScheduleAction::List { json } => {
            let list = client.schedule_list().await?;
            if json {
                print_json(&list)?;
            } else {
                print!("{}", tasks_text(&list.tasks));
                if !list.scheduler_enabled {
                    println!("The scheduler is off in the settings: tasks start only by hand.");
                }
            }
        }
        ScheduleAction::Show { id, json } => {
            let detail = client.schedule_get(id).await?;
            if json {
                print_json(&detail)?;
            } else {
                print!("{}", task_text(&detail.task));
                print!("{}", runs_text(&detail.runs));
            }
        }
        ScheduleAction::Add(args) => {
            let json = args.json;
            let view = client.schedule_save(draft(*args)?).await?;
            if json {
                print_json(&view)?;
            } else {
                print!("{}", task_text(&view));
            }
        }
        ScheduleAction::Enable { id } | ScheduleAction::Disable { id } => {
            let on = matches!(action, ScheduleAction::Enable { .. });
            let view = client.schedule_set_enabled(id, on).await?;
            println!("task {} is {}", view.task.id, if on { "on" } else { "off" });
        }
        ScheduleAction::Run { id, json } => {
            let run = client.schedule_run_now(id).await?;
            if json {
                print_json(&run)?;
            } else {
                println!(
                    "run {} started{}",
                    run.id,
                    run.session_id
                        .map(|s| format!(" in session {s}"))
                        .unwrap_or_default()
                );
            }
        }
        ScheduleAction::Delete { id } => {
            client.schedule_delete(id).await?;
            println!("task {id} deleted");
        }
        ScheduleAction::Runs {
            task,
            limit,
            before,
            json,
        } => {
            let page = client
                .schedule_runs(ScheduleRunsQuery {
                    task_id: task,
                    before,
                    limit,
                })
                .await?;
            if json {
                print_json(&page)?;
            } else {
                print!("{}", runs_text(&page.runs));
                if let Some(next) = page.next_before {
                    println!("more: --before {next}");
                }
            }
        }
        ScheduleAction::Import { folders, yes, json } => {
            if !yes {
                let preview = if folders.is_empty() {
                    client.schedule_import_preview().await?
                } else if client.welcome().protocol_version.minor >= 74 {
                    client
                        .schedule_import_preview_selected(ImportSchedule { folders })
                        .await?
                } else {
                    eprintln!(
                        "Older engine: filtering its bounded preview locally. Upgrade to protocol 1.74 to read only selected folders."
                    );
                    let mut preview = client.schedule_import_preview().await?;
                    select_legacy_preview(&mut preview, &folders);
                    preview
                };
                if json {
                    print_json(&preview)?;
                } else {
                    print!("{}", preview_text(&preview));
                    println!("Import them, switched off, with --yes.");
                }
                return Ok(ExitCode::SUCCESS);
            }
            let done = client.schedule_import(ImportSchedule { folders }).await?;
            if json {
                print_json(&done)?;
            } else {
                for view in &done.created {
                    println!("imported task {} (off): {}", view.task.id, view.task.name);
                }
                for folder in &done.already_imported {
                    println!("imported before: {folder}");
                }
                for folder in &done.not_found {
                    println!("not found: {folder}");
                }
                for folder in &done.refused {
                    println!("refused (task or import limit): {folder}");
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn draft(args: ScheduleAddArgs) -> anyhow::Result<TaskDraft> {
    let agent = match args.agent.as_str() {
        "claude" => AgentKind::Claude,
        "codex" => AgentKind::Codex,
        other => bail!("unknown agent {other:?}: claude or codex"),
    };
    let prompt = if args.prompt == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text
    } else {
        args.prompt
    };
    Ok(TaskDraft {
        provider: None,
        id: None,
        name: args.name,
        description: None,
        prompt,
        cron: Some(args.cron),
        time_zone: args.zone,
        cwd: Some(args.cwd),
        agent,
        model: args.model,
        permission_mode: args.mode,
        enabled: !args.off,
        max_run_secs: args.max_minutes.map(|m| m.saturating_mul(60)),
        max_turns: args.max_turns,
        catch_up_days: args.catch_up_days,
    })
}

/// `2026-12-07 05:00 UTC` for a Unix time in milliseconds.
pub(crate) fn utc(ms: Timestamp) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60
    )
}

/// Year, month and day of a day count since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn when(view: &ScheduleTaskView) -> String {
    match (&view.when, &view.problem, &view.task.cron) {
        (_, Some(problem), _) => format!("unusable: {problem}"),
        (Some(when), _, _) => format!("{} ({})", when.en, view.task.time_zone),
        (None, _, Some(cron)) => cron.clone(),
        (None, _, None) => "no schedule".to_owned(),
    }
}

fn tasks_text(tasks: &[ScheduleTaskView]) -> String {
    if tasks.is_empty() {
        return "no scheduled tasks\n".to_owned();
    }
    let rows: Vec<[String; 5]> = tasks
        .iter()
        .map(|v| {
            [
                v.task.id.to_string(),
                if v.running {
                    "running".to_owned()
                } else if v.task.enabled {
                    "on".to_owned()
                } else {
                    "off".to_owned()
                },
                v.task.name.clone(),
                when(v),
                v.next_run_at.map(utc).unwrap_or_default(),
            ]
        })
        .collect();
    table(["ID", "STATE", "NAME", "WHEN", "NEXT"], &rows)
}

fn task_text(view: &ScheduleTaskView) -> String {
    let task = &view.task;
    let mut out = String::new();
    let _ = writeln!(out, "task {}: {}", task.id, task.name);
    let _ = writeln!(out, "  when:   {}", when(view));
    if let Some(next) = view.next_run_at {
        let _ = writeln!(out, "  next:   {}", utc(next));
    }
    if let Some(last) = &view.last_run {
        let _ = writeln!(
            out,
            "  last:   {} {} ({})",
            utc(last.slot),
            last.status.as_str(),
            last.reason.as_str()
        );
    }
    let _ = writeln!(out, "  state:  {}", if task.enabled { "on" } else { "off" });
    let _ = writeln!(
        out,
        "  folder: {}",
        task.cwd.as_deref().unwrap_or("(not set)")
    );
    let _ = writeln!(
        out,
        "  agent:  {}{}{}",
        task.agent.as_str(),
        task.model
            .as_deref()
            .map(|m| format!(", model {m}"))
            .unwrap_or_default(),
        task.permission_mode
            .as_deref()
            .map(|m| format!(", mode {m}"))
            .unwrap_or_default()
    );
    let budget = [
        task.max_run_secs.map(|s| format!("{} min", s.div_ceil(60))),
        task.max_turns.map(|t| format!("{t} turns")),
    ];
    let budget: Vec<String> = budget.into_iter().flatten().collect();
    if !budget.is_empty() {
        let _ = writeln!(out, "  budget: {}", budget.join(", "));
    }
    let _ = writeln!(out, "  catch up: {} days", task.catch_up_days);
    let _ = writeln!(out, "  prompt:");
    for line in task.prompt.lines() {
        let _ = writeln!(out, "    {}", crate::outbox::visible(line));
    }
    out
}

fn runs_text(runs: &[ScheduleRun]) -> String {
    if runs.is_empty() {
        return "no runs\n".to_owned();
    }
    let rows: Vec<[String; 6]> = runs
        .iter()
        .map(|r| {
            [
                r.id.to_string(),
                r.task_id.to_string(),
                match (r.slot_count, r.last_slot) {
                    (n, Some(last)) if n > 1 => format!("{} .. {} ({n})", utc(r.slot), utc(last)),
                    _ => utc(r.slot),
                },
                r.status.as_str().to_owned(),
                r.reason.as_str().to_owned(),
                r.session_id
                    .as_ref()
                    .map(|s| crate::format::short_id(s).to_owned())
                    .unwrap_or_default(),
            ]
        })
        .collect();
    table(
        ["RUN", "TASK", "START TIME", "STATUS", "REASON", "SESSION"],
        &rows,
    )
}

// A legacy preview marks later copies of the same name and prompt as imported,
// even when the first copy lies outside the selection. Its first row for each
// key tells us whether the key already existed before this batch.
fn select_legacy_preview(preview: &mut ScheduleImportPreview, folders: &[String]) {
    use std::collections::{HashMap, HashSet};

    let wanted: HashSet<_> = folders.iter().map(String::as_str).collect();
    let mut seen = HashMap::new();
    for row in &mut preview.candidates {
        let imported = seen
            .entry((row.name.as_str(), row.prompt.as_str()))
            .or_insert(row.already_imported);
        if wanted.contains(row.folder.as_str()) {
            row.already_imported = *imported;
            *imported = true;
        }
    }
    preview
        .candidates
        .retain(|c| wanted.contains(c.folder.as_str()));
    preview
        .skipped
        .retain(|s| wanted.contains(s.folder.as_str()));
    // The legacy count describes full discovery.
    preview.over_limit = 0;
}

fn preview_text(preview: &ScheduleImportPreview) -> String {
    let mut out = String::new();
    if preview.candidates.is_empty() {
        out.push_str("no Claude Desktop tasks found\n");
    }
    for c in &preview.candidates {
        let _ = writeln!(
            out,
            "{}{}: {}",
            c.folder,
            if c.already_imported {
                " (imported before)"
            } else {
                ""
            },
            c.name
        );
        let _ = writeln!(
            out,
            "  schedule: {} ({})",
            c.cron.as_deref().unwrap_or("not found, set it by hand"),
            preview.time_zone
        );
        let _ = writeln!(
            out,
            "  folder:   {}",
            c.cwd.as_deref().unwrap_or("not found, set it by hand")
        );
        if !c.notes.is_empty() {
            let _ = writeln!(out, "  notes:    {}", c.notes.join(", "));
        }
    }
    if preview.over_limit > 0 {
        let _ = writeln!(
            out,
            "{} folder(s) omitted by the import limit",
            preview.over_limit
        );
    }
    for s in &preview.skipped {
        let _ = writeln!(out, "skipped {}: {}", s.folder, s.reason);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_should_write_the_calendar_date_and_time() {
        assert_eq!(
            [utc(0), utc(1_765_083_600_000), utc(1_709_164_800_000)],
            [
                "1970-01-01 00:00 UTC",
                "2025-12-07 05:00 UTC",
                "2024-02-29 00:00 UTC"
            ]
        );
    }
}
