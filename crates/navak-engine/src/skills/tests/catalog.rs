use super::*;
use navak_ipc::SearchSkills;
use serde_json::json;

const VALUE: &str = "fixture-lantern-iris";

#[tokio::test]
async fn protected_query_is_refused_before_trimming_and_clipping_or_contacting_the_catalog() {
    let env = Env::new();
    let masks = Masking::detached();
    masks.learn(VALUE);
    masks.learn("\u{2003}\tмаркер-слева");
    masks.learn("маркер-справа\t\u{2003}");
    let remote = Arc::new(FakeRemote::default());
    let ops = SkillsOps::with_remote(env.settings.clone(), remote.clone(), masks);
    let query = format!(
        "  {}{VALUE}  ",
        "я".repeat(navak_ipc::MAX_SKILL_QUERY_CHARS - 8)
    );
    for input in [
        query,
        "\u{2003}\tмаркер-слева и текст".into(),
        "текст маркер-справа\t\u{2003}".into(),
    ] {
        let err = ops.search(SearchSkills { query: input }).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert!(!err.message.contains("fixture"));
    }
    assert!(remote.searches.lock().unwrap().is_empty());
    let prefix = "я".repeat(navak_ipc::MAX_SKILL_QUERY_CHARS);
    ops.search(SearchSkills {
        query: format!("\u{2003}{prefix}{VALUE}"),
    })
    .await
    .unwrap();
    assert_eq!(*remote.searches.lock().unwrap(), [prefix]);
}

#[tokio::test]
async fn catalog_fields_are_protected_before_controls_are_removed_and_fields_clipped() {
    let env = Env::new();
    let masks = Masking::detached();
    masks.learn(VALUE);
    masks.learn("plume\nviolet");
    let prefix = "a".repeat(navak_skills::catalog::MAX_FIELD_CHARS - 8);
    let long = format!("{prefix}{VALUE}");
    let safer_name = "print friendly";
    let rows = json!({"skills":[
        {"id":"o/r/pdf","source":"o/r","skillId":"pdf","name":format!("notes plume\nviolet {VALUE}"),"installs":7},
        {"id":&long,"source":"o/r","skillId":"hidden-id"},
        {"id":"o/r/hidden-repo","source":"plume\nviolet/r","skillId":"hidden-repo"},
        {"id":"o/r/fallback-must-not-run","source":"o/r","skillId":&long},
        {"id":"o/r/invisible","source":"o/r","skillId":"fixture-\u{200b}lantern-iris"},
        {"id":"o/r/plain","source":"o/r","name":safer_name},
        {"id":"o/r/boundary","source":"o/r","name":&long},
        {"id":"o/r/joined","source":"o/r","name":format!("{prefix}fixture-\u{200b}lantern-iris")}
    ]});
    let remote = Arc::new(FakeRemote {
        catalog: Some(serde_json::to_vec(&rows).unwrap()),
        ..Default::default()
    });
    let ops = SkillsOps::with_remote(env.settings.clone(), remote, masks);
    let result = ops
        .search(SearchSkills {
            query: "pdf".into(),
        })
        .await
        .unwrap();
    let ids: Vec<_> = result.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["o/r/pdf", "o/r/plain", "o/r/boundary", "o/r/joined"]);
    assert_eq!(result.entries[0].installs, 7);
    assert!(result.entries[0].name.starts_with("notes "));
    assert_eq!(result.entries[1].skill, "plain");
    assert_eq!(result.entries[1].name, safer_name);
    for e in result.entries {
        assert!(
            !e.name.contains("fixture") && !e.name.contains("plume") && !e.name.contains("violet")
        );
        assert!(e.name.chars().count() <= navak_skills::catalog::MAX_FIELD_CHARS);
    }
}

#[tokio::test]
async fn catalog_mask_change_while_waiting_discards_both_results_and_errors() {
    for error in [None, Some(format!("remote diagnostics {VALUE}"))] {
        let env = Env::new();
        let masks = Masking::detached();
        let remote = Arc::new(FakeRemote {
            learn_on_search: Some((masks.clone(), VALUE.into())),
            catalog_error: error,
            ..Default::default()
        });
        let ops = SkillsOps::with_remote(env.settings.clone(), remote.clone(), masks);
        let err = ops
            .search(SearchSkills {
                query: VALUE.into(),
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert!(!err.message.contains(VALUE));
        assert_eq!(remote.searches.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn catalog_transport_details_are_not_returned_even_when_the_transport_shortens_a_value() {
    let env = Env::new();
    let masks = Masking::detached();
    masks.learn(VALUE);
    let remote = Arc::new(FakeRemote {
        catalog_error: Some("remote failed at fixture-lantern...".into()),
        ..Default::default()
    });
    let ops = SkillsOps::with_remote(env.settings.clone(), remote, masks);
    let err = ops
        .search(SearchSkills {
            query: "pdf".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unavailable);
    assert!(!err.message.contains("fixture"));
}
