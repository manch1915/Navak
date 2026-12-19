use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{
    ClientError, ErrorCode, RpcError, SearchHighlight, SearchHit, SearchQuery, SearchResults,
    SearchRole, SearchStatus,
};

use super::highlight::{excerpt, ranges};
use super::*;
use crate::engine::{PanelOp, PanelReply};

/// 2026-12-05 10:00:00 UTC.
const NOW: i64 = 1_796_464_800_000;

fn hit(n: usize) -> SearchHit {
    SearchHit {
        agent: AgentKind::Claude,
        agent_session_id: format!("conv-{n}"),
        project: "C:\\Projects\\navak".to_owned(),
        time: NOW,
        role: SearchRole::Assistant,
        tool: None,
        position: 0,
        excerpt: format!("hit {n}"),
        highlights: Vec::new(),
        session_id: None,
    }
}

fn page(from: usize, count: usize, total: u64) -> Result<PanelReply, ActionError> {
    Ok(PanelReply::SearchResults(Box::new(Found(SearchResults {
        total,
        hits: (from..from + count).map(hit).collect(),
        indexing: false,
    }))))
}

fn query_of(ask: &PanelRequest) -> &SearchQuery {
    match &ask.op {
        PanelOp::SearchQuery(query) => query,
        other => panic!("not a query: {other:?}"),
    }
}

fn typed(search: &mut HistorySearch, text: &str) -> PanelRequest {
    let at = Instant::now();
    search.set_text(text, at);
    search
        .tick(at + DEBOUNCE, NOW, &TimeZone::UTC)
        .unwrap_or_else(|| panic!("no query for {text}"))
}

#[test]
fn the_query_waits_until_typing_stops() {
    let mut search = HistorySearch::new();
    let at = Instant::now();
    search.set_text("ошибка", at);
    assert!(search.busy());
    assert!(
        search
            .tick(at + Duration::from_millis(100), NOW, &TimeZone::UTC)
            .is_none()
    );
    search.set_text("ошибка сборки", at + Duration::from_millis(200));
    assert!(search.tick(at + DEBOUNCE, NOW, &TimeZone::UTC).is_none());
    let ask = search
        .tick(
            at + Duration::from_millis(200) + DEBOUNCE,
            NOW,
            &TimeZone::UTC,
        )
        .unwrap_or_else(|| panic!("no query"));
    assert_eq!(query_of(&ask).text, "ошибка сборки");
    assert_eq!(query_of(&ask).limit, Some(PAGE));
    assert!(HistorySearch::owns(ask.request));
}

#[test]
fn an_answer_to_an_older_query_does_not_replace_the_newer_one() {
    let mut search = HistorySearch::new();
    let first = typed(&mut search, "a");
    let second = typed(&mut search, "ab");
    let answered = search.on_answer(second.request, page(100, 2, 2));
    assert!(answered.asks.is_empty());
    search.on_answer(first.request, page(0, 5, 5));
    assert_eq!(search.hits().len(), 2);
    assert_eq!(search.hits()[0].agent_session_id, "conv-100");
    assert_eq!(search.total(), 2);
}

#[test]
fn the_old_hits_stay_in_place_while_the_next_query_runs() {
    let mut search = HistorySearch::new();
    let first = typed(&mut search, "a");
    search.on_answer(first.request, page(0, 3, 3));
    search.set_text("ab", Instant::now());
    assert_eq!(search.shown(), Shown::Hits);
    assert!(search.busy());
    assert_eq!(search.hits().len(), 3);
    let second = search
        .tick(Instant::now() + DEBOUNCE, NOW, &TimeZone::UTC)
        .unwrap_or_else(|| panic!("no query"));
    assert_eq!(search.shown(), Shown::Hits);
    search.on_answer(second.request, page(0, 0, 0));
    assert_eq!(search.shown(), Shown::Empty);
    assert!(!search.busy());
}

#[test]
fn the_next_page_comes_once_near_the_end_and_only_once() {
    let mut search = HistorySearch::new();
    let first = typed(&mut search, "x");
    search.on_answer(first.request, page(0, 50, 120));
    assert!(search.step(true).is_none(), "far from the end");
    let more = search
        .drawn_to(45)
        .unwrap_or_else(|| panic!("no next page"));
    assert_eq!(query_of(&more).offset, Some(50));
    assert_eq!(query_of(&more).text, "x");
    assert!(
        search.drawn_to(49).is_none(),
        "a page is already on its way"
    );
    search.on_answer(more.request, page(50, 50, 120));
    assert_eq!(search.hits().len(), 100);
    let last = search.page(true).and(None).or_else(|| search.drawn_to(99));
    let last = last.unwrap_or_else(|| panic!("no last page"));
    assert_eq!(query_of(&last).offset, Some(100));
    search.on_answer(last.request, page(100, 20, 120));
    assert_eq!(search.hits().len(), 120);
    assert!(!search.has_more());
    assert!(search.drawn_to(119).is_none());
}

#[test]
fn a_page_of_an_older_query_is_dropped() {
    let mut search = HistorySearch::new();
    let first = typed(&mut search, "x");
    search.on_answer(first.request, page(0, 50, 120));
    let more = search
        .drawn_to(49)
        .unwrap_or_else(|| panic!("no next page"));
    let second = typed(&mut search, "y");
    search.on_answer(more.request, page(50, 50, 120));
    assert_eq!(search.hits().len(), 50);
    search.on_answer(second.request, page(7, 1, 1));
    assert_eq!(search.hits().len(), 1);
    assert_eq!(search.cursor(), 0);
}

#[test]
fn the_cursor_moves_by_rows_and_pages_within_the_hits() {
    let mut search = HistorySearch::new();
    let first = typed(&mut search, "x");
    search.on_answer(first.request, page(0, 25, 25));
    search.step(false);
    assert_eq!(search.cursor(), 0);
    search.page(true);
    assert_eq!(search.cursor(), PAGE_STEP);
    search.page(true);
    search.page(true);
    assert_eq!(search.cursor(), 24);
    search.page(false);
    assert_eq!(search.cursor(), 24 - PAGE_STEP);
}

#[test]
fn a_filter_sends_the_query_at_once_with_its_value() {
    let mut search = HistorySearch::new();
    let tz = TimeZone::UTC;
    let ask = search
        .cycle_agent(NOW, &tz)
        .unwrap_or_else(|| panic!("a filter alone is a query"));
    assert_eq!(query_of(&ask).agent, Some(AgentKind::Claude));
    assert_eq!(query_of(&ask).text, "");
    let ask = search
        .cycle_period(NOW, &tz)
        .unwrap_or_else(|| panic!("no query"));
    // Today starts at the local midnight.
    assert_eq!(query_of(&ask).from, Some(NOW - 10 * 60 * 60 * 1000));
    let folders = vec!["C:\\a".to_owned(), "C:\\b".to_owned()];
    let ask = search
        .cycle_project(&folders, NOW, &tz)
        .unwrap_or_else(|| panic!("no query"));
    assert_eq!(query_of(&ask).project.as_deref(), Some("C:\\a"));
    search.cycle_project(&folders, NOW, &tz);
    search.cycle_project(&folders, NOW, &tz);
    assert_eq!(search.filters().project, None);
    let ask = search
        .cycle_tool(NOW, &tz)
        .unwrap_or_else(|| panic!("no query"));
    assert_eq!(query_of(&ask).tool.as_deref(), Some("Bash"));
}

#[test]
fn periods_go_round_and_reach_back_as_named() {
    let tz = TimeZone::UTC;
    let day = 24 * 60 * 60 * 1000;
    assert_eq!(Period::All.from(NOW, &tz), None);
    assert_eq!(Period::Week.from(NOW, &tz), Some(NOW - 7 * day));
    assert_eq!(Period::Month.from(NOW, &tz), Some(NOW - 30 * day));
    let mut period = Period::All;
    for _ in 0..4 {
        period = period.next();
    }
    assert_eq!(period, Period::All);
}

#[test]
fn tools_named_by_hits_join_the_tool_filter() {
    let mut search = HistorySearch::new();
    let first = typed(&mut search, "x");
    let mut with_tool = hit(1);
    with_tool.tool = Some("mcp__github__search".to_owned());
    search.on_answer(
        first.request,
        Ok(PanelReply::SearchResults(Box::new(Found(SearchResults {
            total: 1,
            hits: vec![with_tool],
            indexing: false,
        })))),
    );
    assert!(search.tools().contains(&"mcp__github__search".to_owned()));
}

#[test]
fn clearing_the_text_forgets_the_hits_and_drops_late_answers() {
    let mut search = HistorySearch::new();
    let first = typed(&mut search, "x");
    search.set_text("", Instant::now());
    assert_eq!(search.shown(), Shown::Hint);
    assert!(!search.busy());
    search.on_answer(first.request, page(0, 3, 3));
    assert!(search.hits().is_empty());
    assert!(
        search
            .tick(Instant::now() + DEBOUNCE, NOW, &TimeZone::UTC)
            .is_none()
    );
}

#[test]
fn an_old_engine_reads_as_unsupported_and_an_off_search_as_off() {
    let old = ClientError::UnsupportedVersion {
        message: "raw".to_owned(),
    };
    assert_eq!(refusal(&old), Some(SearchRefusal::Unsupported));
    let off = ClientError::Rpc(RpcError::new(ErrorCode::Unavailable, "off"));
    assert_eq!(refusal(&off), Some(SearchRefusal::Off));
    let bad = ClientError::Rpc(RpcError::new(ErrorCode::BadRequest, "bad"));
    assert_eq!(refusal(&bad), None);

    let mut search = HistorySearch::new();
    let ask = typed(&mut search, "x");
    search.on_answer(
        ask.request,
        Ok(PanelReply::SearchRefused(SearchRefusal::Unsupported)),
    );
    assert_eq!(search.shown(), Shown::Unsupported);

    let mut search = HistorySearch::new();
    let ask = typed(&mut search, "x");
    let answered = search.on_answer(
        ask.request,
        Ok(PanelReply::SearchRefused(SearchRefusal::Off)),
    );
    assert_eq!(search.shown(), Shown::Off);
    let status = answered
        .asks
        .first()
        .unwrap_or_else(|| panic!("the status is read again"));
    assert_eq!(status.op, PanelOp::SearchStatus);
    // The setting turned back on: the status says so and the panel follows.
    search.on_answer(
        status.request,
        Ok(PanelReply::SearchStatus(Box::new(SearchStatus {
            enabled: true,
            open: true,
            ..SearchStatus::default()
        }))),
    );
    assert_ne!(search.shown(), Shown::Off);
}

#[test]
fn a_status_with_the_search_off_shows_off() {
    let mut search = HistorySearch::new();
    let asks = search.open();
    assert_eq!(asks.len(), 1);
    search.on_answer(
        asks[0].request,
        Ok(PanelReply::SearchStatus(Box::default())),
    );
    assert_eq!(search.shown(), Shown::Off);
}

#[test]
fn a_failed_query_says_so_until_the_next_one_goes() {
    let mut search = HistorySearch::new();
    let ask = typed(&mut search, "x");
    search.on_answer(ask.request, Err(ActionError::Unavailable));
    assert_eq!(search.shown(), Shown::Failed(ActionError::Unavailable));
    let _ = typed(&mut search, "xy");
    assert_eq!(search.shown(), Shown::Searching);
}

#[test]
fn an_answer_still_indexing_reads_the_status_once() {
    let mut search = HistorySearch::new();
    let ask = typed(&mut search, "x");
    let answered = search.on_answer(
        ask.request,
        Ok(PanelReply::SearchResults(Box::new(Found(SearchResults {
            total: 1,
            hits: vec![hit(0)],
            indexing: true,
        })))),
    );
    assert_eq!(answered.asks.len(), 1);
    assert!(search.building());
    let status = SearchStatus {
        enabled: true,
        open: true,
        indexing: true,
        files: 12,
        documents: 3456,
        ..SearchStatus::default()
    };
    let s = &super::strings::HISTORY_SEARCH_RU;
    let line = words::index_text(s, &status, true).unwrap_or_default();
    assert!(line.contains("12") && line.contains("3456"), "{line}");
    let ready = SearchStatus {
        indexing: false,
        ..status
    };
    assert_eq!(words::index_text(s, &ready, false), None);
}

#[test]
fn the_rebuild_goes_only_after_its_confirmation() {
    let mut search = HistorySearch::new();
    let asks = search.ask_rebuild();
    assert!(search.is_open());
    assert!(search.confirming_rebuild());
    assert!(asks.iter().all(|ask| ask.op == PanelOp::SearchStatus));
    search.cancel_rebuild();
    assert!(search.confirm_rebuild().is_none());

    search.ask_rebuild();
    let ask = search
        .confirm_rebuild()
        .unwrap_or_else(|| panic!("no rebuild"));
    assert_eq!(ask.op, PanelOp::SearchRebuild);
    assert!(
        search.confirm_rebuild().is_none(),
        "one confirmation, one rebuild"
    );
    search.on_answer(
        ask.request,
        Ok(PanelReply::SearchStatus(Box::new(SearchStatus {
            enabled: true,
            indexing: true,
            ..SearchStatus::default()
        }))),
    );
    assert_eq!(search.notice(), Some(Notice::RebuildStarted));
}

#[test]
fn opening_a_hit_finds_its_session_or_falls_back_to_its_project() {
    let mut search = HistorySearch::new();
    let ask = typed(&mut search, "x");
    search.on_answer(ask.request, page(0, 3, 3));
    search.select(2);
    let find = lookup(&mut search);
    assert_eq!(
        find.op,
        PanelOp::SearchFindSession {
            agent: AgentKind::Claude,
            agent_session_id: "conv-2".to_owned(),
        }
    );
    let id = SessionId("s-2".to_owned());
    let answered = search.on_answer(
        find.request,
        Ok(PanelReply::SearchSession(Some(id.clone()))),
    );
    assert_eq!(
        answered.open,
        Some(Open::Session {
            id,
            project: "C:\\Projects\\navak".to_owned()
        })
    );

    // No such session (or an engine before 1.28, which the bridge does not
    // ask): the hit's project opens instead.
    let find = lookup(&mut search);
    let answered = search.on_answer(find.request, Ok(PanelReply::SearchSession(None)));
    assert_eq!(
        answered.open,
        Some(Open::Project("C:\\Projects\\navak".to_owned()))
    );
    assert_eq!(search.notice(), Some(Notice::OpenedNearest));
}

fn lookup(search: &mut HistorySearch) -> PanelRequest {
    let answered = search.open_current();
    assert_eq!(answered.open, None, "nothing opens before the lookup");
    let mut asks = answered.asks;
    assert_eq!(asks.len(), 1, "{asks:?}");
    asks.remove(0)
}

#[test]
fn a_hit_that_names_its_session_opens_it_without_a_lookup() {
    let mut search = HistorySearch::new();
    let ask = typed(&mut search, "x");
    let mut named = hit(0);
    named.session_id = Some(SessionId("s-0".to_owned()));
    search.on_answer(
        ask.request,
        Ok(PanelReply::SearchResults(Box::new(Found(SearchResults {
            total: 2,
            hits: vec![named, hit(1)],
            indexing: false,
        })))),
    );
    // A lookup of another hit still under way opens nothing after it.
    search.select(1);
    let pending = lookup(&mut search);
    search.select(0);
    let answered = search.open_current();
    assert!(answered.asks.is_empty(), "{:?}", answered.asks);
    assert_eq!(
        answered.open,
        Some(Open::Session {
            id: SessionId("s-0".to_owned()),
            project: "C:\\Projects\\navak".to_owned(),
        })
    );
    let late = search.on_answer(
        pending.request,
        Ok(PanelReply::SearchSession(Some(SessionId("s-1".to_owned())))),
    );
    assert_eq!(late.open, None);
}

#[test]
fn only_the_latest_lookup_opens_anything() {
    let mut search = HistorySearch::new();
    let ask = typed(&mut search, "x");
    search.on_answer(ask.request, page(0, 3, 3));
    let first = lookup(&mut search);
    let second = lookup(&mut search);
    let id = SessionId("s".to_owned());
    let late = search.on_answer(first.request, Ok(PanelReply::SearchSession(Some(id))));
    assert_eq!(late.open, None);
    let answered = search.on_answer(second.request, Ok(PanelReply::SearchSession(None)));
    assert!(answered.open.is_some());
}

#[test]
fn the_search_numbers_its_requests_apart_from_its_neighbours() {
    let first = RequestId(SEARCH_REQUESTS + 1);
    assert!(HistorySearch::owns(first));
    assert!(!crate::schedule::SchedulePanel::owns(first));
    assert!(crate::schedule::SchedulePanel::owns(RequestId(
        crate::schedule::SCHEDULE_REQUESTS + 1
    )));
    assert!(!HistorySearch::owns(RequestId(
        crate::engine::TERMINAL_REQUESTS
    )));
    const { assert!(SEARCH_REQUESTS < crate::engine::TERMINAL_REQUESTS) };
}

#[test]
fn folders_compare_by_place_not_by_spelling() {
    assert!(same_folder("C:\\Projects\\navak", "c:/projects/navak/"));
    assert!(!same_folder("C:\\Projects\\navak", "C:\\Projects\\skif"));
    assert!(!same_folder("", ""));
}

fn mark(start: u32, end: u32) -> SearchHighlight {
    SearchHighlight { start, end }
}

#[test]
fn cyrillic_matches_are_marked_by_their_bytes() {
    let raw = "Сборка упала: ошибка компоновщика";
    let start = raw.find("ошибка").unwrap_or_default() as u32;
    let out = excerpt(raw, &[mark(start, start + "ошибка".len() as u32)]);
    assert_eq!(out.text, raw);
    assert_eq!(out.marked(), vec!["ошибка"]);
}

#[test]
fn a_range_inside_a_character_widens_to_its_edges() {
    // "ё" takes two bytes; the range starts and ends in the middle of one.
    let raw = "ёлка ёж";
    let out = excerpt(raw, &[mark(1, 3)]);
    assert_eq!(out.marked(), vec!["ёл"]);
    assert!(
        out.marks
            .iter()
            .all(|r| out.text.is_char_boundary(r.start) && out.text.is_char_boundary(r.end))
    );
}

#[test]
fn ranges_past_the_end_overlapping_or_empty_are_cleaned() {
    let raw = "abc def";
    assert_eq!(ranges(raw, &[mark(4, 99)]), vec![4..7]);
    assert_eq!(
        ranges(raw, &[mark(5, 7), mark(0, 2), mark(1, 3)]),
        vec![0..3, 5..7]
    );
    assert!(ranges(raw, &[mark(3, 3), mark(9, 12), mark(5, 2)]).is_empty());
    let out = excerpt(raw, &[mark(40, 50)]);
    assert_eq!(out.text, raw);
    assert!(out.marks.is_empty());
}

#[test]
fn line_breaks_flatten_and_hidden_characters_show_by_code_without_moving_marks() {
    let raw = "one\ntwo\u{200B} three";
    let start = raw.find("three").unwrap_or_default() as u32;
    let out = excerpt(raw, &[mark(0, 3), mark(start, start + 5)]);
    assert_eq!(out.text, "one two<U+200B> three");
    assert_eq!(out.marked(), vec!["one", "three"]);
}

#[test]
fn a_prefix_search_without_marks_shows_the_plain_excerpt() {
    let out = excerpt("конфигурация сервера", &[]);
    assert_eq!(out.text, "конфигурация сервера");
    assert!(out.marks.is_empty());
}

#[test]
fn a_hit_reads_project_agent_role_tool_and_local_time() {
    let s = &super::strings::HISTORY_SEARCH_RU;
    let mut found = hit(0);
    found.role = SearchRole::ToolCall;
    found.tool = Some("Bash".to_owned());
    let line = words::hit_meta(s, &found, NOW, &TimeZone::UTC);
    assert_eq!(
        line,
        "navak · Claude Code · вызов инструмента · Bash · сегодня 10:00"
    );
    found.project = String::new();
    found.time = NOW - 24 * 60 * 60 * 1000;
    let line = words::hit_meta(s, &found, NOW, &TimeZone::UTC);
    assert!(line.starts_with("без проекта"), "{line}");
    assert!(line.ends_with("вчера 10:00"), "{line}");
}

#[test]
fn both_languages_name_every_period_and_role() {
    for s in [
        &super::strings::HISTORY_SEARCH_EN,
        &super::strings::HISTORY_SEARCH_RU,
    ] {
        assert!(
            s.periods
                .iter()
                .chain(s.roles.iter())
                .all(|t| !t.is_empty())
        );
        assert!(s.building.contains("{files}") && s.building.contains("{documents}"));
        assert!(s.failed.contains("{reason}"));
    }
}
