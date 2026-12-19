//! `navak search`: the `search.*` methods by hand.

use std::fmt::Write as _;
use std::process::ExitCode;

use anyhow::{Context as _, bail};
use navak_core::model::AgentKind;
use navak_ipc::{Client, SearchHit, SearchQuery, SearchResults, SearchRole, SearchStatus};

use crate::args::SearchArgs;
use crate::commands::print_json;

/// `navak search ...`.
pub(crate) async fn search(client: &Client, args: SearchArgs) -> anyhow::Result<ExitCode> {
    if args.status || args.rebuild {
        let status = if args.rebuild {
            client.search_rebuild().await?
        } else {
            client.search_status().await?
        };
        if args.json {
            print_json(&status)?;
        } else {
            print!("{}", status_text(&status));
        }
        return Ok(ExitCode::SUCCESS);
    }
    let query = query_of(&args)?;
    let results = client.search(query).await?;
    if args.json {
        print_json(&results)?;
    } else {
        print!("{}", results_text(&results, args.page, args.limit));
    }
    Ok(ExitCode::SUCCESS)
}

fn query_of(args: &SearchArgs) -> anyhow::Result<SearchQuery> {
    if args.page == 0 {
        bail!("--page starts at 1");
    }
    let agent = match args.agent.as_deref() {
        None => None,
        Some("claude") => Some(AgentKind::Claude),
        Some("codex") => Some(AgentKind::Codex),
        Some(other) => bail!("unknown agent {other:?}: claude or codex"),
    };
    let from = args.from.as_deref().map(day_start).transpose()?;
    let to = args
        .to
        .as_deref()
        .map(|d| day_start(d).map(|start| start + DAY_MS - 1))
        .transpose()?;
    Ok(SearchQuery {
        text: args.text.join(" "),
        project: args.project.clone(),
        agent,
        tool: args.tool.clone(),
        from,
        to,
        offset: Some((args.page - 1).saturating_mul(args.limit)),
        limit: Some(args.limit),
    })
}

const DAY_MS: i64 = 86_400_000;

/// `YYYY-MM-DD` to the first millisecond of that day, UTC.
fn day_start(text: &str) -> anyhow::Result<i64> {
    let parts: Vec<&str> = text.split('-').collect();
    let [y, m, d] = parts.as_slice() else {
        bail!("{text:?} is not a date: YYYY-MM-DD");
    };
    let num = |s: &str| {
        s.parse::<i64>()
            .with_context(|| format!("{text:?} is not a date: YYYY-MM-DD"))
    };
    let (y, m, d) = (num(y)?, num(m)?, num(d)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        bail!("{text:?} is not a date: YYYY-MM-DD");
    }
    Ok(days_from_civil(y, m, d) * DAY_MS)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DD HH:MM` UTC of a Unix time in milliseconds.
fn when(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    // Inverse of `days_from_civil`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        rest / 3600,
        rest % 3600 / 60
    )
}

fn role_name(role: SearchRole) -> &'static str {
    match role {
        SearchRole::User => "you",
        SearchRole::Assistant => "agent",
        SearchRole::ToolCall => "call",
        SearchRole::ToolOutput => "output",
        SearchRole::Other => "other",
    }
}

/// The excerpt on one line, matches in `[[` `]]`.
fn marked(hit: &SearchHit) -> String {
    let mut out = String::new();
    let mut at = 0;
    for h in &hit.highlights {
        let (start, end) = (h.start as usize, h.end as usize);
        let (Some(before), Some(word)) = (hit.excerpt.get(at..start), hit.excerpt.get(start..end))
        else {
            continue;
        };
        out.push_str(before);
        out.push_str("[[");
        out.push_str(word);
        out.push_str("]]");
        at = end;
    }
    out.push_str(hit.excerpt.get(at..).unwrap_or(""));
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn results_text(results: &SearchResults, page: u32, limit: u32) -> String {
    let mut out = String::new();
    if results.hits.is_empty() {
        out.push_str("nothing found\n");
    }
    for hit in &results.hits {
        let agent = hit.agent.as_str();
        let tool = hit
            .tool
            .as_deref()
            .map(|t| format!(" {t}"))
            .unwrap_or_default();
        let session = hit
            .session_id
            .as_ref()
            .map(|id| format!(" (session {})", crate::format::short_id(id)))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{}  {agent} {}{session}  {}{tool}  {}",
            when(hit.time),
            hit.agent_session_id,
            role_name(hit.role),
            hit.project
        );
        let _ = writeln!(out, "    {}", marked(hit));
    }
    let shown = u64::from(page - 1) * u64::from(limit) + results.hits.len() as u64;
    let _ = write!(out, "{shown} of {} found", results.total);
    if shown < results.total {
        let _ = write!(out, "; more: --page {}", page + 1);
    }
    out.push('\n');
    if results.indexing {
        out.push_str("indexing still runs: later searches may find more\n");
    }
    out
}

fn status_text(s: &SearchStatus) -> String {
    if !s.enabled {
        return "search is off ([search] enabled = false in config.toml)\n".to_owned();
    }
    let mut out = format!(
        "index: {}\nindexing: {}\nfiles: {}\nplaces: {}\n",
        if s.open { "open" } else { "not opened yet" },
        if s.indexing { "running" } else { "idle" },
        s.files,
        s.documents
    );
    if let Some(at) = s.last_pass_at {
        let _ = writeln!(out, "last pass: {} UTC", when(at));
    }
    if let Some(err) = &s.error {
        let _ = writeln!(out, "error: {err}");
    }
    out
}

#[cfg(test)]
mod tests {
    use navak_ipc::SearchHighlight;

    use super::*;

    #[test]
    fn days_are_utc_and_round_trip_through_the_printed_time() {
        assert_eq!(day_start("1970-01-02").unwrap(), DAY_MS);
        assert_eq!(
            when(day_start("2026-12-05").unwrap() + 3_660_000),
            "2026-12-05 01:01"
        );
        assert!(day_start("2026-13-01").is_err());
        assert!(day_start("yesterday").is_err());
    }

    #[test]
    fn matches_are_marked_and_the_page_hint_counts_earlier_pages() {
        let hit = SearchHit {
            agent: AgentKind::Codex,
            agent_session_id: "id".into(),
            project: "D:/w".into(),
            time: 0,
            role: SearchRole::ToolOutput,
            tool: Some("shell".into()),
            position: 0,
            excerpt: "the build\nfailed".into(),
            highlights: vec![SearchHighlight { start: 4, end: 9 }],
            session_id: None,
        };
        assert_eq!(marked(&hit), "the [[build]] failed");
        let mut known = hit.clone();
        known.session_id = Some(navak_core::model::SessionId("abcdef1234".into()));
        let text = results_text(
            &SearchResults {
                total: 5,
                hits: vec![hit, known],
                indexing: false,
            },
            2,
            1,
        );
        assert!(text.contains("codex id  output shell  D:/w"), "{text}");
        assert!(
            text.contains("codex id (session abcdef12)  output"),
            "{text}"
        );
        assert!(text.ends_with("3 of 5 found; more: --page 3\n"), "{text}");
    }
}
