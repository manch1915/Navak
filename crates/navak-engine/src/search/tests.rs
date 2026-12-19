//! The indexer and the `search.*` answers on sample transcripts of both agents in
//! temporary folders.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::*;

const CLAUDE_ID: &str = "11111111-2222-3333-4444-555555555555";
const CODEX_ID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
/// A value the masking rules catch by its name; it must never be findable.
const SECRET: &str = "Qw7Zr2Kp9Lm4Xn8Vb3Tc6Yh1";

struct Env {
    _dir: tempfile::TempDir,
    data: PathBuf,
    claude: PathBuf,
    codex: PathBuf,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(claude.join("C--work-alpha")).unwrap();
        fs::create_dir_all(codex.join("2026").join("12").join("05")).unwrap();
        Self {
            _dir: dir,
            data,
            claude,
            codex,
        }
    }

    fn search(&self) -> Search {
        self.search_with(crate::secrets::Masking::detached())
    }

    fn search_with(&self, masking: crate::secrets::Masking) -> Search {
        let config = SearchConfig {
            enabled: true,
            start_delay_secs: 3600,
            rescan_minutes: 0,
            codex_sessions_dir: Some(self.codex.clone()),
        };
        Search::new(
            &config,
            &self.data,
            Some(self.claude.clone()),
            None,
            masking,
        )
    }

    fn claude_file(&self) -> PathBuf {
        self.claude
            .join("C--work-alpha")
            .join(format!("{CLAUDE_ID}.jsonl"))
    }

    fn codex_file(&self) -> PathBuf {
        self.codex
            .join("2026")
            .join("12")
            .join("05")
            .join(format!("rollout-2026-12-05T10-00-00-{CODEX_ID}.jsonl"))
    }

    fn write_samples(&self) {
        fs::write(
            self.claude_file(),
            [
                claude_user("2026-12-01T10:00:00Z", "Сборка упала с ошибкой линкера"),
                claude_tool_use(
                    "2026-12-01T10:00:05Z",
                    "t1",
                    "Bash",
                    "cargo build --release",
                ),
                claude_tool_result("2026-12-01T10:00:09Z", "t1", "error: linker failed"),
                claude_user(
                    "2026-12-01T10:01:00Z",
                    &format!("вот настройка password={SECRET} для теста"),
                ),
            ]
            .concat(),
        )
        .unwrap();
        fs::write(
            self.codex_file(),
            [
                format!(
                    "{{\"timestamp\":\"2026-12-03T08:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{CODEX_ID}\",\"cwd\":\"D:/work/beta\"}}}}\n"
                ),
                codex_message("2026-12-03T08:00:01Z", "user", "please update the deployment manifest"),
                codex_message("2026-12-03T08:00:02Z", "assistant", "Обновил манифест развёртывания"),
            ]
            .concat(),
        )
        .unwrap();
    }
}

fn claude_user(time: &str, text: &str) -> String {
    let line = serde_json::json!({
        "type": "user", "cwd": "C:/work/alpha", "timestamp": time,
        "sessionId": CLAUDE_ID, "message": {"role": "user", "content": text}
    });
    format!("{line}\n")
}

fn claude_tool_use(time: &str, id: &str, name: &str, command: &str) -> String {
    let line = serde_json::json!({
        "type": "assistant", "cwd": "C:/work/alpha", "timestamp": time,
        "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": id, "name": name, "input": {"command": command}}
        ]}
    });
    format!("{line}\n")
}

fn claude_tool_result(time: &str, id: &str, text: &str) -> String {
    let line = serde_json::json!({
        "type": "user", "cwd": "C:/work/alpha", "timestamp": time,
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": id, "content": text}
        ]}
    });
    format!("{line}\n")
}

fn codex_message(time: &str, role: &str, text: &str) -> String {
    let kind = if role == "user" {
        "input_text"
    } else {
        "output_text"
    };
    let line = serde_json::json!({
        "timestamp": time, "type": "response_item",
        "payload": {"type": "message", "role": role, "content": [{"type": kind, "text": text}]}
    });
    format!("{line}\n")
}

fn pass(search: &Search) {
    let inner = search.inner.as_ref().unwrap();
    inner.pass();
    assert_eq!(inner.progress().error, None);
}

fn q(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.to_owned(),
        ..SearchQuery::default()
    }
}

async fn find(search: &Search, query: SearchQuery) -> Vec<(AgentKind, String)> {
    search
        .query(query)
        .await
        .unwrap()
        .hits
        .into_iter()
        .map(|h| (h.agent, h.excerpt))
        .collect()
}

fn ms(text: &str) -> i64 {
    parse::parse_rfc3339(text) * 1000
}

#[tokio::test]
async fn russian_and_english_words_are_found_in_both_agents_histories() {
    let env = Env::new();
    env.write_samples();
    let search = env.search();
    pass(&search);

    let ru = search.query(q("ошибка")).await.unwrap();
    assert_eq!(ru.total, 1);
    let hit = &ru.hits[0];
    assert_eq!(
        (
            hit.agent,
            hit.agent_session_id.as_str(),
            hit.project.as_str()
        ),
        (AgentKind::Claude, CLAUDE_ID, "C:/work/alpha")
    );
    assert_eq!((hit.role, hit.position), (SearchRole::User, 0));
    assert_eq!(hit.time, ms("2026-12-01T10:00:00Z"));
    let marked: Vec<&str> = hit
        .highlights
        .iter()
        .map(|h| &hit.excerpt[h.start as usize..h.end as usize])
        .collect();
    assert_eq!(marked, ["ошибкой"]);

    let en = find(&search, q("deployment")).await;
    assert_eq!(en.len(), 1);
    assert_eq!(en[0].0, AgentKind::Codex);
    // Russian forms across the agents: "развёртывания" by "развертывание".
    assert_eq!(find(&search, q("развертывание")).await.len(), 1);
    let status = search.status().await;
    assert_eq!(
        (status.files, status.open, status.indexing),
        (2, true, false)
    );
    assert!(status.documents >= 6, "{status:?}");
}

#[tokio::test]
async fn filters_narrow_by_project_agent_tool_and_dates() {
    let env = Env::new();
    env.write_samples();
    let search = env.search();
    pass(&search);
    let all = |f: fn(&mut SearchQuery)| {
        let mut query = q("");
        f(&mut query);
        query
    };

    let codex = find(&search, all(|q| q.agent = Some(AgentKind::Codex))).await;
    assert_eq!(codex.len(), 2);
    assert!(codex.iter().all(|(a, _)| *a == AgentKind::Codex));
    let beta = find(&search, all(|q| q.project = Some("D:/work/beta".into()))).await;
    assert_eq!(beta.len(), 2);
    let bash = search
        .query(all(|q| q.tool = Some("Bash".into())))
        .await
        .unwrap();
    let roles: Vec<_> = bash.hits.iter().map(|h| h.role).collect();
    assert_eq!(roles.len(), 2);
    assert!(roles.contains(&SearchRole::ToolCall) && roles.contains(&SearchRole::ToolOutput));
    let late = all(|q| q.from = Some(parse::parse_rfc3339("2026-12-02T00:00:00Z") * 1000));
    assert!(
        find(&search, late)
            .await
            .iter()
            .all(|(a, _)| *a == AgentKind::Codex)
    );
    let early = all(|q| q.to = Some(parse::parse_rfc3339("2026-12-02T00:00:00Z") * 1000));
    assert!(
        find(&search, early)
            .await
            .iter()
            .all(|(a, _)| *a == AgentKind::Claude)
    );
    let page = search
        .query(SearchQuery {
            limit: Some(1),
            offset: Some(1),
            ..all(|q| q.agent = Some(AgentKind::Codex))
        })
        .await
        .unwrap();
    assert_eq!((page.total, page.hits.len()), (2, 1));
    let bad = search
        .query(SearchQuery {
            limit: Some(0),
            ..q("x")
        })
        .await
        .unwrap_err();
    assert_eq!(bad.code, ErrorCode::BadRequest);
}

#[tokio::test]
async fn an_appended_file_is_read_from_where_it_stopped() {
    let env = Env::new();
    env.write_samples();
    let search = env.search();
    pass(&search);
    let before = search.status().await.documents;

    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(env.claude_file())
        .unwrap();
    file.write_all(claude_user("2026-12-01T11:00:00Z", "новая строка про миграцию").as_bytes())
        .unwrap();
    // A line still being written is left for the next pass.
    file.write_all(b"{\"type\":\"user\",\"message\":{\"content\":\"half")
        .unwrap();
    drop(file);
    pass(&search);

    assert_eq!(find(&search, q("миграция")).await.len(), 1);
    assert_eq!(find(&search, q("ошибка")).await.len(), 1, "no duplicates");
    assert_eq!(search.status().await.documents, before + 1);
    let state = state::State::load(&env.data.join("index-files.json"));
    let entry = &state.files[&env.claude_file().to_string_lossy().into_owned()];
    let len = fs::metadata(env.claude_file()).unwrap().len();
    assert!(entry.offset < len, "the unfinished line is not consumed");
}

#[tokio::test]
async fn a_cut_or_replaced_file_is_indexed_again_from_the_start() {
    let env = Env::new();
    env.write_samples();
    let search = env.search();
    pass(&search);

    fs::write(
        env.claude_file(),
        claude_user("2026-12-01T12:00:00Z", "совсем другой текст"),
    )
    .unwrap();
    pass(&search);
    assert!(find(&search, q("ошибка")).await.is_empty());
    assert_eq!(find(&search, q("другой")).await.len(), 1);

    // Same length, different start: replaced, not appended.
    let text = fs::read_to_string(env.claude_file()).unwrap();
    fs::write(env.claude_file(), text.replace("совсем", "вполне")).unwrap();
    // Two writes within one clock tick can leave the time unchanged; the size is.
    let later = std::time::SystemTime::now() + Duration::from_secs(10);
    fs::File::options()
        .write(true)
        .open(env.claude_file())
        .unwrap()
        .set_modified(later)
        .unwrap();
    pass(&search);
    assert!(find(&search, q("совсем")).await.is_empty());
    assert_eq!(find(&search, q("вполне")).await.len(), 1);

    fs::remove_file(env.codex_file()).unwrap();
    pass(&search);
    assert!(find(&search, q("deployment")).await.is_empty());
    assert_eq!(search.status().await.files, 1);
}

#[tokio::test]
async fn a_rebuild_clears_and_builds_the_index_again() {
    let env = Env::new();
    env.write_samples();
    let search = env.search();
    pass(&search);
    let documents = search.status().await.documents;

    let status = search.rebuild().await.unwrap();
    assert!(status.enabled);
    pass(&search);
    assert_eq!(search.status().await.documents, documents);
    assert_eq!(find(&search, q("ошибка")).await.len(), 1);
    assert!(
        !search
            .inner
            .as_ref()
            .unwrap()
            .rebuild
            .load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn a_record_that_does_not_match_the_index_rebuilds_without_duplicates() {
    let env = Env::new();
    env.write_samples();
    let search = env.search();
    pass(&search);
    let documents = search.status().await.documents;
    let path = env.data.join("index-files.json");
    let mut state = state::State::load(&path);
    state.opstamp += 100;
    state.save(&path).unwrap();

    pass(&search);
    assert_eq!(search.status().await.documents, documents);
}

#[tokio::test]
async fn a_damaged_or_older_index_is_built_again() {
    let env = Env::new();
    env.write_samples();
    // This cache was inventoried before being damaged. Its replay policy records no
    // historical known-value redactions; all its transcripts can be rebuilt honestly.
    let setup = env.search();
    pass(&setup);
    drop(setup);
    let index = env.data.join("index");
    fs::write(
        index.join("skiff-search.version"),
        "skiff-search schema 0\n",
    )
    .unwrap();
    fs::write(index.join("meta.json"), "{broken").unwrap();
    let search = env.search();
    pass(&search);
    assert_eq!(find(&search, q("ошибка")).await.len(), 1);
}

#[tokio::test]
async fn a_masked_secret_is_not_found_nor_shown() {
    let env = Env::new();
    env.write_samples();
    let search = env.search();
    pass(&search);

    assert!(find(&search, q(SECRET)).await.is_empty());
    assert!(find(&search, q("Qw7Zr2*")).await.is_empty());
    let shown = find(&search, q("настройка")).await;
    assert_eq!(shown.len(), 1);
    assert!(!shown[0].1.contains(SECRET), "{}", shown[0].1);
    let on_disk = dir_bytes(&env.data.join("index"));
    assert!(
        !on_disk
            .windows(SECRET.len())
            .any(|w| w == SECRET.as_bytes()),
        "the secret is in the index files"
    );
}

/// Fake and plain: no rule takes it for a key, only the known set does.
const KNOWN: &str = "plain-owner-index-value";
/// Base64 of `u:` and [`KNOWN`], as in `Authorization: Basic`.
const KNOWN_BASIC: &str = "dTpwbGFpbi1vd25lci1pbmRleC12YWx1ZQ==";

fn write_known(env: &Env) {
    fs::write(
        env.claude_file(),
        [
            claude_user("2026-12-01T10:00:00Z", &format!("connect with {KNOWN} now")),
            claude_tool_result(
                "2026-12-01T10:00:09Z",
                "t1",
                &format!("header Authorization: Basic {KNOWN_BASIC} sent"),
            ),
        ]
        .concat(),
    )
    .unwrap();
}

fn assert_known_hidden(shown: &[(AgentKind, String)]) {
    for (_, text) in shown {
        assert!(!text.contains("plain-owner"), "{text}");
        assert!(!text.contains("bGFpbi1vd25lci1pbmRleC12YWx1ZQ"), "{text}");
        // The `Basic` header is also a rule's find: indexed before the value was learned,
        // it carries the rule's label.
        assert!(text.contains("‹secret: "), "{text}");
    }
    assert!(shown.iter().any(|(_, text)| text.contains("known-secret")));
}

#[tokio::test]
async fn a_known_value_plain_or_in_base64_is_masked_before_it_is_indexed() {
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    masking.learn(KNOWN);
    let search = env.search_with(masking);
    pass(&search);

    assert!(find(&search, q(KNOWN)).await.is_empty());
    let shown = [
        find(&search, q("connect")).await,
        find(&search, q("header")).await,
    ]
    .concat();
    assert_eq!(shown.len(), 2);
    assert_known_hidden(&shown);
    let on_disk = dir_bytes(&env.data.join("index"));
    for value in [KNOWN, KNOWN_BASIC] {
        assert!(
            !on_disk.windows(value.len()).any(|w| w == value.as_bytes()),
            "a known value is in the index files"
        );
    }
}

#[tokio::test]
async fn a_value_learned_after_indexing_is_masked_in_what_a_search_returns() {
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let search = env.search_with(masking.clone());
    pass(&search);
    let before = find(&search, q("connect")).await;
    assert!(before[0].1.contains(KNOWN), "{}", before[0].1);

    masking.learn(KNOWN);

    let shown = [
        find(&search, q("connect")).await,
        find(&search, q("header")).await,
    ]
    .concat();
    assert_eq!(shown.len(), 2);
    assert_known_hidden(&shown);
    let hits = search.query(q("connect")).await.unwrap().hits;
    for mark in &hits[0].highlights {
        assert_eq!(
            &hits[0].excerpt[mark.start as usize..mark.end as usize],
            "connect"
        );
    }
}

#[tokio::test]
async fn a_late_value_leaves_unchanged_index_files_without_restoring_an_expired_mask() {
    let env = Env::new();
    let masking = crate::secrets::Masking::detached();
    let expired = "formercredentialfixture";
    let late = "latercredentialfixture";
    let temporary = masking.known().scope(expired).unwrap();
    fs::write(
        env.claude_file(),
        claude_user("2026-12-01T10:00:00Z", &format!("anchor {expired} {late}")),
    )
    .unwrap();
    let search = env.search_with(masking.clone());
    pass(&search);
    assert_eq!(find(&search, q(late)).await.len(), 1);
    assert!(find(&search, q(expired)).await.is_empty());

    drop(temporary);
    masking.learn(late);
    pass(&search);

    assert!(find(&search, q(late)).await.is_empty());
    assert!(find(&search, q(expired)).await.is_empty());
    let shown = find(&search, q("anchor")).await;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].1.matches("known-secret").count(), 2);
    let bytes = dir_bytes(&env.data.join("index"));
    for secret in [late, expired] {
        assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
    }
}

#[tokio::test]
async fn a_scoped_addition_removed_before_the_pass_still_scrubs_the_index() {
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let search = env.search_with(masking.clone());
    pass(&search);
    let temporary = masking.known().scope(KNOWN).unwrap();
    drop(temporary);
    assert!(!masking.known().current().matches(KNOWN));
    assert!(find(&search, q(KNOWN)).await.is_empty());
    assert!(
        find(&search, q("connect")).await[0]
            .1
            .contains("known-secret")
    );
}

#[tokio::test]
async fn a_retired_mask_survives_rebuild_and_a_replaced_transcript_with_the_same_head() {
    let env = Env::new();
    // The head hash alone cannot distinguish these two transcripts.
    let prefix = claude_user("2026-12-01T10:00:00Z", &"x".repeat(4500));
    let old = format!(
        "{prefix}{}",
        claude_user("2026-12-01T10:00:01Z", &format!("anchor {KNOWN}"))
    );
    fs::write(env.claude_file(), &old).unwrap();
    let masking = crate::secrets::Masking::detached();
    let search = env.search_with(masking.clone());
    pass(&search);
    let scoped = masking.known().scope(KNOWN).unwrap();
    drop(scoped);
    assert!(find(&search, q(KNOWN)).await.is_empty());
    {
        use std::io::Write as _;
        fs::OpenOptions::new()
            .append(true)
            .open(env.claude_file())
            .unwrap()
            .write_all(claude_user("2026-12-01T10:00:04Z", "appendedafterexpiry").as_bytes())
            .unwrap();
    }
    let unrelated = env
        .claude_file()
        .parent()
        .unwrap()
        .join("new-unprotected-session.jsonl");
    fs::write(
        unrelated,
        claude_user("2026-12-01T10:00:05Z", "newsessionfirstrecord"),
    )
    .unwrap();
    pass(&search);
    assert_eq!(find(&search, q("appendedafterexpiry")).await.len(), 1);
    assert_eq!(find(&search, q("newsessionfirstrecord")).await.len(), 1);
    assert!(find(&search, q(KNOWN)).await.is_empty());
    let denied = search.rebuild().await.unwrap_err();
    assert_eq!(denied.code, ErrorCode::Unavailable);
    assert!(denied.message.contains("index-remask.recover"));
    drop(search);
    let search = env.search();
    let replaced = format!(
        "{prefix}{}{}",
        claude_user("2026-12-01T10:00:01Z", "changed"),
        claude_user("2026-12-01T10:00:02Z", &format!("replacement {KNOWN}"))
    );
    fs::write(env.claude_file(), replaced).unwrap();
    let bystander = env
        .claude_file()
        .parent()
        .unwrap()
        .join("bystander-session.jsonl");
    fs::write(
        bystander,
        claude_user("2026-12-01T10:02:03Z", "bystandercontinues"),
    )
    .unwrap();
    search.inner.as_ref().unwrap().pass();
    assert_eq!(find(&search, q("bystandercontinues")).await.len(), 1);
    assert!(
        search
            .status()
            .await
            .error
            .unwrap()
            .contains("index-remask.recover")
    );
    assert!(find(&search, q(KNOWN)).await.is_empty());
    assert!(find(&search, q("replacement")).await.is_empty());
    assert_eq!(find(&search, q("anchor")).await.len(), 1);
}

#[tokio::test]
async fn newly_indexed_temporary_values_survive_restart_and_long_tool_output_boundaries() {
    let env = Env::new();
    let temporary = format!("crossboundaryfixture {}", "x".repeat(70_000));
    let raw = claude_tool_result(
        "2026-12-01T10:00:00Z",
        "use-1",
        &format!("anchor {temporary}"),
    );
    fs::write(env.claude_file(), raw).unwrap();
    let masking = crate::secrets::Masking::detached();
    let lease = masking.known().scope(&temporary).unwrap();
    let search = env.search_with(masking);
    pass(&search);
    drop(lease);
    assert!(find(&search, q("crossboundaryfixture")).await.is_empty());
    assert_eq!(find(&search, q("anchor")).await.len(), 1);
    drop(search);
    let restarted = env.search();
    assert!(restarted.rebuild().await.is_err());
    assert!(find(&restarted, q("crossboundaryfixture")).await.is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn a_pinned_old_segment_is_retried_in_the_background_without_another_search() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let search = env.search_with(masking.clone());
    pass(&search);
    let old = fs::read_dir(env.data.join("index"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "store"))
        .unwrap();
    let pin = fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&old)
        .unwrap();
    let task = search.start().unwrap();
    masking.learn(KNOWN);
    let marker = env.data.join("index-remask.pending");
    tokio::time::timeout(Duration::from_secs(20), async {
        while search.status().await.error.is_none() {
            tokio::time::sleep(Duration::from_millis(40)).await
        }
    })
    .await
    .unwrap();
    assert!(marker.is_file());
    drop(pin);
    tokio::time::timeout(Duration::from_secs(20), async {
        while marker.exists() {
            tokio::time::sleep(Duration::from_millis(40)).await
        }
    })
    .await
    .unwrap();
    assert!(!old.exists());
    search.stop();
    task.await.unwrap();
}

#[tokio::test]
async fn explicitly_requested_recovery_rolls_forward_if_the_engine_stops_after_clear() {
    let env = Env::new();
    write_known(&env);
    let search = env.search();
    pass(&search);
    fs::write(
        env.data.join("index-remask.recover"),
        "start-after-current-history-v1",
    )
    .unwrap();
    let inner = search.inner.as_ref().unwrap();
    inner.history.fence_all_sources().unwrap();
    let index = inner.open().unwrap();
    let mut writer = index
        .writer(navak_search::WriterOptions::default())
        .unwrap();
    writer.clear().unwrap();
    writer.finish().unwrap();
    drop(index);
    drop(search);
    let restarted = env.search();
    pass(&restarted);
    assert!(find(&restarted, q("connect")).await.is_empty());
    assert!(!env.data.join("index-remask.recover").exists());
    assert!(
        restarted
            .status()
            .await
            .error
            .unwrap()
            .contains("subsequent")
    );
}

#[test]
fn padded_consent_cannot_authorize_a_recovery() {
    let env = Env::new();
    fs::create_dir_all(&env.data).unwrap();
    let marker = env.data.join("index-remask.recover");
    fs::write(
        &marker,
        format!("start-after-current-history-v1{}", " ".repeat(8192)),
    )
    .unwrap();
    let search = env.search();
    assert!(
        search
            .inner
            .as_ref()
            .unwrap()
            .history
            .recovery_requested()
            .is_err()
    );
}

#[test]
fn an_open_search_retains_its_directory_even_before_the_first_document() {
    let env = Env::new();
    let search = env.search();
    let handle = search.inner.as_ref().unwrap().open().unwrap();
    let original = env.data.join("index");
    let changed = env.data.join("moved-empty-fixture");
    let attempt = fs::rename(&original, &changed);
    // Restore the private fixture even on an older engine that did not hold it.
    if attempt.is_ok() {
        fs::rename(&changed, &original).unwrap();
    }
    assert!(attempt.is_err());
    drop(handle);
    drop(search);
    fs::rename(&original, &changed).unwrap();
}

#[tokio::test]
async fn an_authorized_recovery_rejects_a_linked_index_before_opening_its_target() {
    let env = Env::new();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(&env.data).unwrap();
    let sentinel = outside.path().join("meta.json");
    fs::write(&sentinel, "outside fixture").unwrap();
    fs::write(
        outside.path().join("skiff-search.version"),
        "skiff-search schema 0\n",
    )
    .unwrap();
    navak_win::junction::create(&env.data.join("index"), outside.path()).unwrap();
    fs::write(
        env.data.join("index-remask.recover"),
        "start-after-current-history-v1",
    )
    .unwrap();
    let search = env.search();
    assert!(search.query(q("fixture")).await.is_err());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "outside fixture");
    assert!(env.data.join("index-remask.recover").is_file());
}

#[tokio::test]
async fn recovery_does_not_remove_foreign_files_from_a_damaged_cache() {
    let env = Env::new();
    env.write_samples();
    let original = env.search();
    pass(&original);
    drop(original);
    let index = env.data.join("index");
    fs::write(index.join("meta.json"), "{corrupt").unwrap();
    let unrelated = index.join("owner-fixture.txt");
    fs::write(&unrelated, "ordinary unrelated fixture").unwrap();
    fs::write(
        env.data.join("index-remask.recover"),
        "start-after-current-history-v1",
    )
    .unwrap();
    let recovery = env.search();
    assert!(recovery.query(q("anchor")).await.is_err());
    assert_eq!(
        fs::read_to_string(unrelated).unwrap(),
        "ordinary unrelated fixture"
    );
    assert!(env.data.join("index-remask.recover").exists());
}

#[tokio::test]
async fn a_verified_checkpoint_restores_the_searchable_history_and_its_existing_guards() {
    // Move only the derived directory in this test's private temp root. The historical
    // checkpoint and the replacement engine use the same real synthetic source paths.
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let first = env.search_with(masking.clone());
    pass(&first);
    drop(masking.known().scope(KNOWN).unwrap());
    assert_eq!(find(&first, q("connect")).await.len(), 1);
    assert!(find(&first, q(KNOWN)).await.is_empty());
    drop(first);
    let checkpoint = env.data.with_file_name("verified-search-checkpoint");
    fs::rename(&env.data, &checkpoint).unwrap();
    fs::create_dir(&env.data).unwrap();
    fs::write(
        env.data.join("index-remask.recover"),
        "start-after-current-history-v1",
    )
    .unwrap();
    let limited = env.search();
    pass(&limited);
    assert!(find(&limited, q("connect")).await.is_empty());
    drop(limited);
    fs::rename(
        &env.data,
        env.data.with_file_name("limited-search-checkpoint"),
    )
    .unwrap();
    fs::rename(&checkpoint, &env.data).unwrap();
    let restored = env.search();
    assert_eq!(find(&restored, q("connect")).await.len(), 1);
    assert!(find(&restored, q(KNOWN)).await.is_empty());
    assert!(restored.rebuild().await.is_err());
}

#[tokio::test]
async fn queries_cannot_overtake_an_already_published_growth_notification() {
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let (entered, seen) = tokio::sync::oneshot::channel();
    let entered = std::sync::Mutex::new(Some(entered));
    let (release, wait) = std::sync::mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    masking.known().on_growth(move |_| {
        if let Some(signal) = entered.lock().unwrap().take() {
            let _ = signal.send(());
            let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(15));
        }
    });
    let search = env.search_with(masking.clone());
    pass(&search);
    let adding = tokio::task::spawn_blocking(move || masking.learn(KNOWN));
    seen.await.unwrap();
    let result = search.query(q(KNOWN)).await;
    release.send(()).unwrap();
    adding.await.unwrap();
    assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
    assert!(find(&search, q(KNOWN)).await.is_empty());
}

#[tokio::test]
async fn a_missing_or_rolled_back_replay_policy_cannot_enable_raw_rebuilds() {
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let first = env.search_with(masking.clone());
    pass(&first);
    let path = env.data.join("index-replay-policy-v1.json");
    let earlier = fs::read(&path).unwrap();
    drop(masking.known().scope(KNOWN).unwrap());
    assert!(find(&first, q(KNOWN)).await.is_empty());
    drop(first);
    assert!(env.data.join("index-replay-policy.required").exists());
    for contents in [Some(earlier.as_slice()), None] {
        if let Some(bytes) = contents {
            fs::write(&path, bytes).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        let restarted = env.search();
        assert!(restarted.rebuild().await.is_err());
        assert!(restarted.query(q("connect")).await.is_err());
    }
}

#[tokio::test]
async fn a_second_crash_cannot_clear_a_new_registration_using_an_old_receipt() {
    let env = Env::new();
    fs::write(
        env.claude_file(),
        claude_user(
            "2026-12-01T10:00:00Z",
            &format!("anchor {KNOWN} secondfixturevalue"),
        ),
    )
    .unwrap();
    let masking = crate::secrets::Masking::detached();
    let first = env.search_with(masking.clone());
    pass(&first);
    masking.learn(KNOWN);
    let path = env.data.join("index-remask.pending");
    let old: u128 = fs::read_to_string(&path).unwrap().parse().unwrap();
    first
        .inner
        .as_ref()
        .unwrap()
        .open()
        .unwrap()
        .remask_text(
            navak_search::WriterOptions::default(),
            &masking.known().current(),
            Lang::En,
            old,
        )
        .unwrap();
    drop(first);
    let masking = crate::secrets::Masking::detached();
    let second = env.search_with(masking.clone());
    drop(masking.known().scope("secondfixturevalue").unwrap());
    let new: u128 = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_ne!(old, new);
    drop(second);
    let restarted = env.search();
    assert_eq!(
        restarted.query(q("anchor")).await.unwrap_err().code,
        ErrorCode::Unavailable
    );
    assert!(path.is_file());
}

#[tokio::test]
async fn explicit_recovery_without_backup_skips_old_and_partial_rows_then_indexes_appends() {
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let first = env.search_with(masking.clone());
    pass(&first);
    masking.learn(KNOWN);
    drop(first);
    let data = env.claude_file();
    let mut old = fs::read_to_string(&data).unwrap();
    old.push_str("{\"type\":\"user\",");
    fs::write(&data, &old).unwrap();
    let search = env.search();
    assert!(search.query(q("connect")).await.is_err());
    fs::write(
        env.data.join("index-remask.recover"),
        "start-after-current-history-v1\n",
    )
    .unwrap();
    search.rebuild().await.unwrap();
    pass(&search);
    assert!(search.status().await.error.unwrap().contains("subsequent"));
    assert!(find(&search, q("connect")).await.is_empty());
    assert!(!env.data.join("index-remask.pending").exists());
    assert!(!env.data.join("index-remask.recover").exists());
    assert_eq!(fs::read_to_string(&data).unwrap(), old);
    let row = claude_user("2026-12-01T10:01:00Z", "wholefutureline");
    let tail = format!("{}{}", r#""message":{"content":"partialoldvalue"}}"#, "\n");
    fs::write(&data, format!("{old}{tail}{row}")).unwrap();
    pass(&search);
    assert!(find(&search, q("partialoldvalue")).await.is_empty());
    assert_eq!(find(&search, q("wholefutureline")).await.len(), 1);
    assert!(find(&search, q(KNOWN)).await.is_empty());
    drop(search);
    let restarted = env.search();
    assert!(
        restarted
            .status()
            .await
            .error
            .unwrap()
            .contains("subsequent")
    );
    assert!(restarted.rebuild().await.is_err());
    // Replacing a file can preserve its entire old prefix, including the first 4 KiB.
    let replacement = data.with_extension("replacement");
    fs::write(
        &replacement,
        format!(
            "{}{}",
            fs::read_to_string(&data).unwrap(),
            claude_user("2026-12-01T10:02:00Z", "copiedextrarecord")
        ),
    )
    .unwrap();
    fs::rename(replacement, &data).unwrap();
    pass(&restarted);
    assert!(find(&restarted, q("copiedextrarecord")).await.is_empty());
    // A source first discovered after recovery may have been copied from an old archive.
    let next = data.parent().unwrap().join("another-fixture.jsonl");
    fs::write(
        &next,
        claude_user("2026-12-01T10:03:00Z", "oldcopiedhistory"),
    )
    .unwrap();
    pass(&restarted);
    assert!(find(&restarted, q("oldcopiedhistory")).await.is_empty());
    let empty = data.parent().unwrap().join("empty-fixture.jsonl");
    fs::write(&empty, "").unwrap();
    pass(&restarted);
    fs::write(
        &empty,
        claude_user("2026-12-01T10:04:00Z", "firstnewrecord"),
    )
    .unwrap();
    pass(&restarted);
    assert_eq!(find(&restarted, q("firstnewrecord")).await.len(), 1);
}

#[tokio::test]
async fn a_completed_clean_scan_can_finish_cleanup_after_a_crash_without_touching_meta() {
    let env = Env::new();
    env.write_samples();
    let search = env.search();
    pass(&search);
    let index = search.inner.as_ref().unwrap().open().unwrap();
    let stamp = index.committed_opstamp().unwrap();
    let meta = fs::read(env.data.join("index/meta.json")).unwrap();
    fs::write(
        env.data.join("index-remask.pending"),
        format!("clean-v1/43/{stamp}"),
    )
    .unwrap();
    drop(index);
    drop(search);
    let restarted = env.search();
    pass(&restarted);
    assert!(!env.data.join("index-remask.pending").exists());
    assert_eq!(meta, fs::read(env.data.join("index/meta.json")).unwrap());
    assert!(!find(&restarted, q("ошибка")).await.is_empty());
}

#[tokio::test]
async fn a_published_scrub_recovers_old_offsets_after_restart() {
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let search = env.search_with(masking.clone());
    pass(&search);
    masking.learn(KNOWN);
    let ticket = fs::read_to_string(env.data.join("index-remask.pending"))
        .unwrap()
        .parse()
        .unwrap();
    {
        let index = search.inner.as_ref().unwrap().open().unwrap();
        index
            .remask_text(
                navak_search::WriterOptions::default(),
                &masking.known().current(),
                Lang::En,
                ticket,
            )
            .unwrap();
    }
    drop(search);
    let restart = env.search();
    pass(&restart);
    assert!(find(&restart, q(KNOWN)).await.is_empty());
    assert!(
        find(&restart, q("connect")).await[0]
            .1
            .contains("known-secret")
    );
    assert!(!env.data.join("index-remask.pending").exists());
}

#[tokio::test]
async fn a_restart_with_the_same_masks_keeps_the_index_and_offsets() {
    let env = Env::new();
    write_known(&env);
    let setup = crate::secrets::Masking::detached();
    setup.learn(KNOWN);
    let search = env.search_with(setup);
    pass(&search);
    drop(search);
    let meta = env.data.join("index/meta.json");
    let offsets = env.data.join("index-files.json");
    let old_meta = fs::read(&meta).unwrap();
    let old_offsets = fs::read(&offsets).unwrap();
    let new_masks = crate::secrets::Masking::detached();
    new_masks.learn(KNOWN);
    let restart = env.search_with(new_masks);
    pass(&restart);
    assert_eq!(fs::read(meta).unwrap(), old_meta);
    assert_eq!(fs::read(offsets).unwrap(), old_offsets);
    assert!(!env.data.join("index-remask.pending").exists());
}

#[tokio::test]
async fn an_unpublished_scrub_refuses_search_and_rebuild_after_restart() {
    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let search = env.search_with(masking.clone());
    pass(&search);
    masking.learn(KNOWN);
    drop(search);
    let restart = env.search();
    restart.inner.as_ref().unwrap().pass();
    let error = restart.query(q("connect")).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Unavailable);
    assert!(error.message.contains("restore"));
    assert!(restart.status().await.error.is_some());
    assert_eq!(
        restart.rebuild().await.unwrap_err().code,
        ErrorCode::Unavailable
    );
}

#[tokio::test]
async fn a_query_in_flight_rechecks_its_mask_before_returning_named_results() {
    use std::future::Future as _;
    use std::task::{Context, Wake, Waker};

    struct ReaderDone(Notify);
    impl Wake for ReaderDone {
        fn wake(self: Arc<Self>) {
            self.0.notify_one();
        }
    }

    let env = Env::new();
    write_known(&env);
    let masking = crate::secrets::Masking::detached();
    let search = env.search_with(masking.clone());
    pass(&search);
    let store = navak_store::Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let held = store.clone();
    let database = tokio::spawn(async move {
        held.call(move |_| {
            entered.send(()).unwrap();
            resume.recv().unwrap();
            Ok(())
        })
        .await
    });
    waiting.await.unwrap();
    let mut reply = std::pin::pin!(search.query_named(q("connect"), &store));
    let reader = Arc::new(ReaderDone(Notify::new()));
    let waker = Waker::from(reader.clone());
    {
        // The first poll can only queue the index read.
        let _hold = search.inner.as_ref().unwrap().index.lock().unwrap();
        assert!(
            reply
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
    }
    reader.0.notified().await;
    // The hits are ready. This poll queues the session lookup behind the held SQLite job.
    assert!(
        reply
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending()
    );
    masking.learn(KNOWN);
    release.send(()).unwrap();
    database.await.unwrap().unwrap();
    let page = reply.await.unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.hits.len(), 1);
    let hit = &page.hits[0];
    assert!(hit.excerpt.contains("known-secret"));
    assert!(!hit.excerpt.contains(KNOWN));
    for mark in &hit.highlights {
        assert_eq!(
            &hit.excerpt[mark.start as usize..mark.end as usize],
            "connect"
        );
    }
}

#[tokio::test]
async fn ordinary_text_is_indexed_and_shown_unchanged_with_known_values_set() {
    let env = Env::new();
    env.write_samples();
    let masking = crate::secrets::Masking::detached();
    masking.learn(KNOWN);
    let search = env.search_with(masking);
    pass(&search);

    let shown = find(&search, q("deployment")).await;
    assert_eq!(shown.len(), 1);
    assert!(
        shown[0].1.contains("please update the deployment manifest"),
        "{}",
        shown[0].1
    );
    assert!(!shown[0].1.contains("secret"), "{}", shown[0].1);
}

#[tokio::test]
async fn a_search_that_is_off_says_so() {
    let env = Env::new();
    let config = SearchConfig {
        enabled: false,
        ..SearchConfig::default()
    };
    let search = Search::new(
        &config,
        &env.data,
        Some(env.claude.clone()),
        None,
        crate::secrets::Masking::detached(),
    );

    let err = search.query(q("x")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Unavailable);
    assert!(err.message.contains("[search] enabled"), "{}", err.message);
    assert_eq!(
        search.rebuild().await.unwrap_err().code,
        ErrorCode::Unavailable
    );
    assert!(!search.status().await.enabled);
    assert!(search.start().is_none());
    assert!(!env.data.join("index").exists());
}

#[tokio::test]
async fn a_search_opens_the_index_and_starts_the_first_pass_before_the_delay() {
    let env = Env::new();
    env.write_samples();
    let search = env.search();
    let task = search.start().unwrap();
    assert!(!search.status().await.open);

    let first = search.query(q("ошибка")).await.unwrap();
    assert!(search.status().await.open);
    let mut found = first.total;
    for _ in 0..200 {
        if found == 1 && !search.status().await.indexing {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        found = search.query(q("ошибка")).await.unwrap().total;
    }
    assert_eq!(found, 1);
    search.stop();
    task.await.unwrap();
}

fn dir_bytes(dir: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_file() {
            out.extend(fs::read(p).unwrap());
        }
    }
    out
}

#[tokio::test]
async fn transcripts_of_further_configuration_folders_are_found() {
    let env = Env::new();
    env.write_samples();
    // A Claude Code run with its own folder keeps its transcripts under it.
    let home = env.data.join("homes").join("x");
    const OTHER_ID: &str = "99999999-2222-3333-4444-555555555555";
    let project = home.join("projects").join("C--work-gamma");
    fs::create_dir_all(&project).unwrap();
    let line = serde_json::json!({
        "type": "user", "cwd": "C:/work/gamma", "timestamp": "2026-12-04T09:00:00Z",
        "sessionId": OTHER_ID, "message": {"role": "user", "content": "сборка в другой папке"}
    });
    fs::write(
        project.join(format!("{OTHER_ID}.jsonl")),
        format!("{line}\n"),
    )
    .unwrap();
    let config = SearchConfig {
        enabled: true,
        start_delay_secs: 3600,
        rescan_minutes: 0,
        codex_sessions_dir: Some(env.codex.clone()),
    };
    let folders = HistoryFolders(std::sync::Arc::new(move || {
        vec![(AgentKind::Claude, home.clone())]
    }));
    let search = Search::new(
        &config,
        &env.data,
        Some(env.claude.clone()),
        Some(folders),
        crate::secrets::Masking::detached(),
    );
    pass(&search);

    let both = search.query(q("сборка")).await.unwrap();
    let mut found: Vec<String> = both
        .hits
        .iter()
        .map(|h| h.agent_session_id.clone())
        .collect();
    found.sort();
    assert_eq!(found, [CLAUDE_ID.to_owned(), OTHER_ID.to_owned()]);
}
