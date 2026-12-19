//! Searching an index built from small hand-written sessions.

#![allow(clippy::unwrap_used, reason = "test helpers")]

use std::path::Path;

use navak_redact::{KnownSecrets, Lang, Redactor, Rules};
use navak_search::{
    Event, PreparedSession, Query, Role, SCHEMA_VERSION, SearchError, SearchIndex, SessionMeta,
    WriterOptions,
};

const SECRET: &str = "Zx81-planted-known-secret-QQ";
/// Body of a made-up GitHub token; the prefix is added at run time so no file of the
/// repository holds a string shaped like a real token.
const TOKEN_BODY: &str = "R2d2C3poX9aB7cD1eF4gH6iJ8kL0mN2oP4qS";

fn github_token() -> String {
    format!("{}_{TOKEN_BODY}", "ghp")
}

fn redactor() -> Redactor {
    Redactor::new(
        Rules::builtin().unwrap(),
        KnownSecrets::from_values([SECRET]),
        Lang::En,
    )
}

fn meta(session: &str, agent: &str, project: &str) -> SessionMeta {
    SessionMeta {
        session: session.into(),
        agent: agent.into(),
        project: project.into(),
    }
}

fn ev(position: u64, time: i64, role: Role, tool: Option<&str>, text: &str) -> Event {
    Event {
        position,
        time,
        role,
        tool: tool.map(str::to_owned),
        text: text.into(),
    }
}

const DAY: i64 = 86_400;
const T0: i64 = 1_760_000_000;

fn sessions() -> Vec<(SessionMeta, Vec<Event>)> {
    vec![
        (
            meta("s-ru", "claude", "C:/Projects/navak"),
            vec![
                ev(1, T0, Role::User, None, "Сборка упала с ошибка в линкере"),
                ev(
                    2,
                    T0,
                    Role::Assistant,
                    None,
                    "Проблема решён, поиск не работает только в окне",
                ),
                ev(3, T0, Role::Assistant, None, "Теперь поиск работает"),
                ev(4, T0, Role::Assistant, None, "Изменил конфигурация движка"),
            ],
        ),
        (
            meta("s-code", "codex", "C:/Projects/other"),
            vec![
                ev(
                    10,
                    T0 + 10 * DAY,
                    Role::ToolCall,
                    Some("Bash"),
                    "cargo test -p navak-store",
                ),
                ev(
                    11,
                    T0 + 10 * DAY,
                    Role::ToolOutput,
                    Some("Bash"),
                    "error in crates/navak-store/src/lib.rs: parse_transcript_line failed in SessionManager",
                ),
                ev(
                    12,
                    T0 + 10 * DAY,
                    Role::ToolOutput,
                    Some("Read"),
                    &format!(
                        "export TOKEN={SECRET}\nGITHUB={}\nunrelated tail",
                        github_token()
                    ),
                ),
            ],
        ),
    ]
}

fn build(dir: &Path) -> SearchIndex {
    let index = SearchIndex::open_or_create(dir).unwrap();
    let r = redactor();
    let mut w = index.writer(WriterOptions::default()).unwrap();
    for (m, evs) in sessions() {
        w.replace_session(&PreparedSession::new(m, evs, &r))
            .unwrap();
    }
    w.finish().unwrap();
    index
}

fn positions(index: &SearchIndex, q: &Query) -> Vec<u64> {
    let mut p: Vec<u64> = index
        .search(q)
        .unwrap()
        .hits
        .iter()
        .map(|h| h.position)
        .collect();
    p.sort_unstable();
    p
}

fn find(index: &SearchIndex, text: &str) -> Vec<u64> {
    positions(index, &Query::new(text))
}

fn stores(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "store"))
        .map(|p| {
            let bytes = std::fs::read(&p).unwrap();
            (p, bytes)
        })
        .collect()
}

fn one(session: &str, position: u64, text: &str) -> PreparedSession {
    PreparedSession::new(
        meta(session, "codex", "fixture"),
        [ev(position, 0, Role::User, None, text)],
        &redactor(),
    )
}

#[test]
fn remasking_preserves_extreme_signed_times_and_unsigned_positions() {
    let dir = tempfile::tempdir().unwrap();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    let mut writer = index.writer(WriterOptions::default()).unwrap();
    writer
        .append_session(&PreparedSession::new(
            meta("limits", "codex", "test"),
            [
                ev(0, i64::MIN, Role::User, None, "lowerstamp sentinelfixture"),
                ev(
                    u64::MAX,
                    i64::MAX,
                    Role::User,
                    None,
                    "upperstamp sentinelfixture",
                ),
            ],
            &redactor(),
        ))
        .unwrap();
    writer.finish().unwrap();
    index
        .remask_text(
            WriterOptions::default(),
            &KnownSecrets::from_values(["sentinelfixture"]),
            Lang::En,
            71,
        )
        .unwrap();
    for (text, expected) in [
        ("lowerstamp", (i64::MIN, 0)),
        ("upperstamp", (i64::MAX, u64::MAX)),
    ] {
        let q = Query::new(text);
        let hit = index.search(&q).unwrap().hits.remove(0);
        assert_eq!((hit.time, hit.position), expected);
    }
}

#[test]
fn a_late_value_crossing_the_stored_tool_output_boundary_loses_its_partial_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    let known = "fixture-crossing-the-stored-boundary";
    let lead = format!(
        "anchor{} ",
        " ".repeat(navak_search::TOOL_OUTPUT_CAP - 7 - 12)
    );
    let mut writer = index.writer(WriterOptions::default()).unwrap();
    writer
        .append_session(&PreparedSession::new(
            meta("cap", "claude", "test"),
            [ev(
                1,
                1,
                Role::ToolOutput,
                Some("fixture"),
                &format!("{lead}{known}"),
            )],
            &redactor(),
        ))
        .unwrap();
    writer.finish().unwrap();
    let changed = index
        .remask_text(
            WriterOptions::default(),
            &KnownSecrets::from_values([known]),
            Lang::En,
            91,
        )
        .unwrap();
    assert_eq!(changed.rewritten, 1);
    let mut result = index.search(&Query::new("anchor")).unwrap();
    assert!(
        !result
            .hits
            .pop()
            .unwrap()
            .excerpt
            .text
            .contains("fixture-cross")
    );
    assert!(
        index
            .search(&Query::new("fixture"))
            .unwrap()
            .hits
            .is_empty()
    );
}

#[test]
fn late_mask_expansion_preserves_the_byte_cap_unicode_and_complete_old_and_new_labels() {
    use std::collections::BTreeMap;
    use tantivy::schema::Value as _;
    let dir = tempfile::tempdir().unwrap();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    let cap = navak_search::TOOL_OUTPUT_CAP;
    let value = "qzmask";
    let label = Lang::En.label(navak_redact::KNOWN_SECRET);
    let old_label = Lang::Ru.label(navak_redact::KNOWN_SECRET);
    let prefix = "я".repeat((cap - value.len()) / 2);
    let before_old = "a".repeat(cap - value.len() - old_label.len() - 1);
    let multibyte = "界";
    let mut writer = index.writer(WriterOptions::default()).unwrap();
    writer
        .append_session(&PreparedSession::new(
            meta("cap-fixture", "codex", "example"),
            [
                ev(1, 0, Role::ToolOutput, None, &format!("{prefix}{value}")),
                ev(
                    2,
                    0,
                    Role::ToolOutput,
                    None,
                    &format!("{value}{before_old}{old_label}z"),
                ),
                ev(
                    3,
                    0,
                    Role::ToolOutput,
                    None,
                    &format!("{value}{}", multibyte.repeat(cap)),
                ),
            ],
            &redactor(),
        ))
        .unwrap();
    writer.finish().unwrap();
    index
        .remask_text(
            WriterOptions::default(),
            &KnownSecrets::from_values([value]),
            Lang::En,
            73,
        )
        .unwrap();
    let raw = tantivy::Index::open_in_dir(dir.path()).unwrap();
    let fields = raw.schema();
    let (text, position) = (
        fields.get_field("text").unwrap(),
        fields.get_field("position").unwrap(),
    );
    let searcher = raw.reader().unwrap().searcher();
    let mut records = BTreeMap::new();
    for segment in searcher.segment_readers() {
        let store = segment.get_store_reader(1).unwrap();
        for id in segment.doc_ids_alive() {
            let doc: tantivy::TantivyDocument = store.get(id).unwrap();
            let p = doc.get_first(position).unwrap().as_u64().unwrap();
            records.insert(p, doc.get_first(text).unwrap().as_str().unwrap().to_owned());
        }
    }
    assert_eq!(records.len(), 3);
    assert!(records.values().all(|s| s.len() <= cap));
    assert_eq!(records[&1], prefix);
    assert_eq!(records[&2], format!("{label}{before_old}"));
    assert_eq!(
        records[&3],
        format!(
            "{label}{}",
            multibyte.repeat((cap - label.len()) / multibyte.len())
        )
    );
}

#[test]
fn a_clean_mask_scan_keeps_its_commit_and_all_documents() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    let old_stamp = index.committed_opstamp().unwrap();
    let old_meta = std::fs::read(dir.path().join("meta.json")).unwrap();
    let original = stores(dir.path());
    let docs = index.num_docs().unwrap();
    let result = index
        .remask_text(
            WriterOptions::default(),
            &KnownSecrets::from_values([SECRET]),
            Lang::En,
            4,
        )
        .unwrap();
    index
        .collect_obsolete_files(WriterOptions::default())
        .unwrap();
    assert_eq!(
        (result.inspected, result.rewritten, result.replaced_segments),
        (docs, 0, 0)
    );
    assert_eq!(result.opstamp, old_stamp);
    assert_eq!(
        std::fs::read(dir.path().join("meta.json")).unwrap(),
        old_meta
    );
    assert_eq!(stores(dir.path()), original);
}

#[test]
fn remasking_one_segment_keeps_the_clean_segment_files() {
    let dir = tempfile::tempdir().unwrap();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    let mut writer = index.writer(WriterOptions::default()).unwrap();
    writer
        .append_session(&one("clean", 1, "public control"))
        .unwrap();
    writer.finish().unwrap();
    let clean = stores(dir.path());
    assert_eq!(clean.len(), 1);
    let mut writer = index.writer(WriterOptions::default()).unwrap();
    writer
        .append_session(&one("dirty", 2, "public latercredentialfixture"))
        .unwrap();
    writer.finish().unwrap();
    assert_eq!(stores(dir.path()).len(), 2);

    let result = index
        .remask_text(
            WriterOptions::default(),
            &KnownSecrets::from_values(["latercredentialfixture"]),
            Lang::En,
            5,
        )
        .unwrap();
    index
        .collect_obsolete_files(WriterOptions::default())
        .unwrap();
    assert_eq!((result.rewritten, result.replaced_segments), (1, 1));
    let after = stores(dir.path());
    for (path, bytes) in clean {
        assert_eq!(after.get(&path), Some(&bytes));
    }
    assert!(find(&index, "latercredentialfixture").is_empty());
    assert_eq!(find(&index, "public"), [1, 2]);
}

#[test]
fn a_tombstone_in_a_live_segment_requires_a_physical_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    let mut writer = index.writer(WriterOptions::default()).unwrap();
    let late = "deletedcredentialfixture";
    writer.append_session(&one("deleted", 1, late)).unwrap();
    writer.append_session(&one("live", 2, "ordinary")).unwrap();
    writer.finish().unwrap();
    let original = stores(dir.path());
    assert_eq!(original.len(), 1);
    // Suppress automatic merging to model a persisted segment with one dead document.
    let raw = tantivy::Index::open_in_dir(dir.path()).unwrap();
    let mut writer: tantivy::IndexWriter = raw.writer_with_num_threads(1, 15_000_000).unwrap();
    writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
    writer.delete_term(tantivy::Term::from_field_text(
        raw.schema().get_field("session").unwrap(),
        "deleted",
    ));
    writer.commit().unwrap();
    writer.wait_merging_threads().unwrap();
    drop(raw);
    assert!(find(&index, late).is_empty());
    assert_eq!(stores(dir.path()), original);
    let result = index
        .remask_text(
            WriterOptions::default(),
            &KnownSecrets::from_values([late]),
            Lang::En,
            6,
        )
        .unwrap();
    index
        .collect_obsolete_files(WriterOptions::default())
        .unwrap();
    assert_eq!(
        (result.inspected, result.rewritten, result.replaced_segments),
        (0, 1, 1)
    );
    assert!(original.keys().all(|path| !path.exists()));
    assert_eq!(find(&index, "ordinary"), [2]);
}

#[test]
fn remasking_a_stored_index_keeps_expired_masks_and_excludes_deleted_documents() {
    let tmp = tempfile::tempdir().unwrap();
    let destination = tmp.path().join("replacement");
    let source = SearchIndex::open_or_create(&destination).unwrap();
    let session = meta("synthetic", "codex", "example");
    let late = "latercredentialfixture";
    let mut writer = source.writer(WriterOptions::default()).unwrap();
    let old = PreparedSession::new(
        session.clone(),
        [ev(1, 1, Role::User, None, "obsolete")],
        &redactor(),
    );
    writer.replace_session(&old).unwrap();
    writer.commit().unwrap();
    let current = PreparedSession::new(
        session,
        [ev(
            7,
            3,
            Role::ToolCall,
            Some("mock"),
            &format!("anchor {SECRET} {late}"),
        )],
        &redactor(),
    );
    writer.replace_session(&current).unwrap();
    writer.finish().unwrap();
    assert_eq!(find(&source, late), [7]);

    let before = source.committed_opstamp().unwrap();
    let stamp = source
        .remask_text(
            WriterOptions::default(),
            &KnownSecrets::from_values([late]),
            Lang::En,
            7,
        )
        .unwrap();
    assert_eq!(
        source.remask_receipt().unwrap(),
        Some((7, before, stamp.opstamp))
    );
    source
        .collect_obsolete_files(WriterOptions::default())
        .unwrap();
    drop(source);
    let replacement = SearchIndex::open_or_create(&destination).unwrap();
    let page = replacement.search(&Query::new("anchor")).unwrap();
    assert_eq!(page.total, 1);
    let hit = &page.hits[0];
    assert_eq!(hit.excerpt.text.matches("known-secret").count(), 2);
    assert_eq!((hit.position, hit.time, hit.role), (7, 3, Role::ToolCall));
    assert_eq!(hit.tool.as_deref(), Some("mock"));
    for absent in [late, SECRET, "obsolete"] {
        assert!(find(&replacement, absent).is_empty());
    }
    for entry in std::fs::read_dir(destination).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        for value in [late, SECRET] {
            assert!(
                !bytes
                    .windows(value.len())
                    .any(|part| part == value.as_bytes())
            );
        }
    }
}

#[test]
fn russian_cases_and_yo() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    assert_eq!(find(&index, "ошибкой"), [1]);
    assert_eq!(find(&index, "решен"), [2]);
    assert_eq!(find(&index, "конфигурации"), [4]);
    assert_eq!(find(&index, "сборкой"), [1]);
}

#[test]
fn a_phrase_keeps_its_negation() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    assert_eq!(find(&index, "\"не работает\""), [2]);
    assert_eq!(find(&index, "работает"), [2, 3]);
}

#[test]
fn identifier_parts_and_paths() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    assert_eq!(find(&index, "Manager"), [11]);
    assert_eq!(find(&index, "SessionManager"), [11]);
    assert_eq!(find(&index, "session manager"), [11]);
    assert_eq!(find(&index, "parse_transcript_line"), [11]);
    assert_eq!(find(&index, "transcript"), [11]);
    assert_eq!(find(&index, "transcript_line"), [11]);
    assert_eq!(find(&index, "crates/navak-store/src/lib.rs"), [11]);
    assert_eq!(find(&index, "lib.rs"), [11]);
    assert!(find(&index, "lib.rs/navak-store").is_empty());
}

#[test]
fn prefixes() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    assert_eq!(find(&index, "конфиг*"), [4]);
    assert_eq!(find(&index, "ошибка*"), [1]);
    assert_eq!(find(&index, "SessionMan*"), [11]);
    assert_eq!(find(&index, "navak-st*"), [10, 11]);
}

#[test]
fn filters_by_project_agent_tool_and_time() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    let q = |f: &dyn Fn(&mut Query)| {
        let mut q = Query::new("navak");
        f(&mut q);
        positions(&index, &q)
    };
    assert_eq!(q(&|_| {}), [10, 11]);
    assert_eq!(
        q(&|q| q.project = Some("C:/Projects/other".into())),
        [10, 11]
    );
    assert!(q(&|q| q.project = Some("C:/Projects/navak".into())).is_empty());
    assert!(q(&|q| q.agent = Some("claude".into())).is_empty());
    assert_eq!(q(&|q| q.agent = Some("codex".into())), [10, 11]);
    let mut all = Query::new("");
    all.tool = Some("Bash".into());
    assert_eq!(positions(&index, &all), [10, 11]);
    let mut early = Query::new("");
    early.to = Some(T0 + DAY);
    assert_eq!(positions(&index, &early), [1, 2, 3, 4]);
    let mut late = Query::new("");
    late.from = Some(T0 + 5 * DAY);
    late.to = Some(T0 + 20 * DAY);
    assert_eq!(positions(&index, &late), [10, 11, 12]);
}

#[test]
fn reindexing_a_session_leaves_no_duplicates_and_drops_old_text() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    let before = index.num_docs().unwrap();
    let r = redactor();
    let mut w = index.writer(WriterOptions::default()).unwrap();
    for (m, evs) in sessions() {
        w.replace_session(&PreparedSession::new(m, evs, &r))
            .unwrap();
    }
    w.commit().unwrap();
    assert_eq!(index.num_docs().unwrap(), before);
    assert_eq!(find(&index, "ошибкой"), [1]);

    let (m, mut evs) = sessions().remove(0);
    evs.truncate(1);
    evs[0].text = "переписанный текст".into();
    w.replace_session(&PreparedSession::new(m, evs, &r))
        .unwrap();
    w.commit().unwrap();
    assert!(find(&index, "ошибкой").is_empty());
    assert_eq!(find(&index, "переписанный"), [1]);
    assert_eq!(index.num_docs().unwrap(), before - 3);
}

#[test]
fn appending_keeps_the_documents_already_there() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    let before = index.num_docs().unwrap();
    let r = redactor();
    let mut w = index.writer(WriterOptions::default()).unwrap();
    let (m, _) = sessions().remove(0);
    let added = vec![ev(40, T0, Role::User, None, "дописанная строка")];
    w.append_session(&PreparedSession::new(m, added, &r))
        .unwrap();
    w.commit().unwrap();
    assert_eq!(find(&index, "ошибкой"), [1]);
    assert_eq!(find(&index, "дописанная"), [40]);
    assert_eq!(index.num_docs().unwrap(), before + 1);
}

#[test]
fn clearing_empties_the_index_and_each_commit_moves_the_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    let built = index.committed_opstamp().unwrap();
    let mut w = index.writer(WriterOptions::default()).unwrap();
    w.clear().unwrap();
    let stamp = w.commit().unwrap();
    assert!(stamp > built);
    assert_eq!(index.committed_opstamp().unwrap(), stamp);
    assert_eq!(index.num_docs().unwrap(), 0);
    assert!(find(&index, "ошибкой").is_empty());
}

#[test]
fn deleting_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    let mut w = index.writer(WriterOptions::default()).unwrap();
    w.delete_session("s-code");
    w.commit().unwrap();
    assert!(find(&index, "SessionManager").is_empty());
    assert_eq!(index.num_docs().unwrap(), 4);
}

#[test]
fn uncommitted_changes_are_not_seen_and_rollback_drops_them() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    let mut w = index.writer(WriterOptions::default()).unwrap();
    w.delete_session("s-code");
    assert_eq!(find(&index, "SessionManager"), [11]);
    w.rollback().unwrap();
    w.commit().unwrap();
    assert_eq!(find(&index, "SessionManager"), [11]);
}

#[test]
fn secrets_are_not_searchable_nor_shown() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    for probe in [
        SECRET,
        "Zx81",
        "planted",
        "\"planted known secret\"",
        &github_token(),
        TOKEN_BODY,
        &format!("{}_R2d2*", "ghp"),
    ] {
        assert!(find(&index, probe).is_empty(), "found {probe}");
    }
    // The document itself is there, masked.
    let page = index.search(&Query::new("unrelated")).unwrap();
    assert_eq!(page.hits.len(), 1);
    let text = &page.hits[0].excerpt.text;
    assert!(
        !text.contains("planted") && !text.contains("R2d2"),
        "{text}"
    );
}

#[test]
fn odd_characters_in_the_query_are_text() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    for s in [
        "\"",
        "\"\"",
        "*",
        "***",
        "a*b*",
        "(ошибка",
        "ошибка)",
        "title:ошибка",
        "+ошибка -линкер",
        "ошибка~2",
        "[a TO z]",
        "{}^$\\",
        "\"незакрытая фраза",
        "\u{0}\u{1f600}",
        "ё*",
        "-",
        "AND OR NOT",
        &"x".repeat(5000),
        &"ab* ".repeat(500),
    ] {
        index.search(&Query::new(s)).unwrap();
    }
    assert_eq!(find(&index, "(ошибкой)"), [1]);
    assert_eq!(find(&index, "title:ошибкой"), find(&index, "title ошибкой"));
    assert!(find(&index, "***").is_empty());
}

#[test]
fn pages_and_excerpts() {
    let dir = tempfile::tempdir().unwrap();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    let r = redactor();
    let evs: Vec<Event> = (0..25)
        .map(|i| {
            ev(
                i,
                T0 + i as i64,
                Role::Assistant,
                None,
                &format!("запись номер {i} про сборку"),
            )
        })
        .collect();
    let mut w = index.writer(WriterOptions::default()).unwrap();
    w.replace_session(&PreparedSession::new(meta("s", "claude", "p"), evs, &r))
        .unwrap();
    w.commit().unwrap();

    let mut q = Query::new("сборка");
    q.limit = 10;
    let first = index.search(&q).unwrap();
    assert_eq!(first.total, 25);
    assert_eq!(first.hits.len(), 10);
    q.offset = 20;
    let last = index.search(&q).unwrap();
    assert_eq!(last.hits.len(), 5);
    let seen: std::collections::HashSet<u64> = first
        .hits
        .iter()
        .chain(&last.hits)
        .map(|h| h.position)
        .collect();
    assert_eq!(seen.len(), 15);

    let hit = &first.hits[0];
    assert_eq!(hit.session, "s");
    assert_eq!(hit.time, T0 + hit.position as i64);
    let marked: Vec<&str> = hit
        .excerpt
        .highlights
        .iter()
        .map(|r| &hit.excerpt.text[r.clone()])
        .collect();
    assert_eq!(marked, ["сборку"]);
}

#[test]
fn another_schema_version_asks_for_a_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    drop(build(dir.path()));
    std::fs::write(
        dir.path().join("skiff-search.version"),
        "skiff-search schema 999\n",
    )
    .unwrap();
    let err = SearchIndex::open_or_create(dir.path()).unwrap_err();
    assert!(
        matches!(err, SearchError::SchemaVersion { found: 999, expected } if expected == SCHEMA_VERSION),
        "{err}"
    );
    assert!(err.to_string().contains("rebuild"), "{err}");
}

#[test]
fn a_foreign_folder_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "mine").unwrap();
    let err = SearchIndex::open_or_create(dir.path()).unwrap_err();
    assert!(matches!(err, SearchError::Foreign), "{err}");
    let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(names.len(), 1);
}

#[test]
fn damaged_files_are_reported_not_panicked() {
    let dir = tempfile::tempdir().unwrap();
    drop(build(dir.path()));
    std::fs::write(dir.path().join("meta.json"), "{ not json").unwrap();
    let err = SearchIndex::open_or_create(dir.path()).unwrap_err();
    assert!(matches!(err, SearchError::Corrupt), "{err}");

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("skiff-search.version"), "garbage").unwrap();
    let err = SearchIndex::open_or_create(dir.path()).unwrap_err();
    assert!(matches!(err, SearchError::Corrupt), "{err}");
}

#[test]
fn a_half_created_index_is_finished() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("skiff-search.version"),
        format!("skiff-search schema {SCHEMA_VERSION}\n"),
    )
    .unwrap();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    assert_eq!(index.num_docs().unwrap(), 0);
}

#[test]
fn a_second_writer_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let index = build(dir.path());
    let other = SearchIndex::open_or_create(dir.path()).unwrap();
    let _w = index.writer(WriterOptions::default()).unwrap();
    let err = other.writer(WriterOptions::default()).unwrap_err();
    assert!(matches!(err, SearchError::Locked), "{err}");
}

#[test]
fn errors_hold_no_path_or_query() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("секретный-проект");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("x"), "").unwrap();
    let err = SearchIndex::open_or_create(&sub).unwrap_err();
    assert!(!format!("{err} {err:?}").contains("секретный"));
}
