//! `skills.*` through a real engine and the `navak` console, with every agent folder in a
//! temporary one and the network pointed at an address that does not answer.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use common::{TestEnv, stderr, stdout};
use navak_core::model::AgentKind;
use navak_ipc::{ErrorCode, InstallSkill, PreviewSkill, SetSkillState, SkillScope};

fn skills_env(name: &str) -> TestEnv {
    let env = TestEnv::new(name);
    let home = env.home();
    std::fs::write(
        env.config_path(),
        format!(
            "schema_version = 9\n\
             [claude]\npath = '{fake}'\n\
             [history]\nrescan_minutes = 0\nprojects_dir = '{history}'\n\
             [notifications]\nenabled = false\n\
             [tray]\nenabled = false\n\
             [search]\nenabled = false\n\
             [skills]\nclaude_dir = '{claude}'\ncodex_dir = '{codex}'\nagents_dir = '{agents}'\n\
             catalog_url = 'http://127.0.0.1:9/'\ngithub_api_url = 'http://127.0.0.1:9/'\n\
             github_raw_url = 'http://127.0.0.1:9/'\n",
            fake = env.fake.display(),
            history = home.join("history").display(),
            claude = home.join("claude").display(),
            codex = home.join("codex").display(),
            agents = home.join("agents").display(),
        ),
    )
    .unwrap();
    let skill = home.join("claude").join("skills").join("pdf");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: pdf\ndescription: Reads PDF files.\n---\nBody.\n",
    )
    .unwrap();
    env
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_are_listed_and_switched_in_the_given_folders_and_shown_by_the_console() {
    let mut env = skills_env("skills-list");
    env.start_engine().await;
    let client = env.client().await;

    let before = client.skills_list(None).await.unwrap();
    client
        .skills_set_state(SetSkillState {
            agent: AgentKind::Claude,
            name: "pdf".to_owned(),
            state: "off".to_owned(),
            scope: None,
            cwd: None,
            skill_md: None,
        })
        .await
        .unwrap();
    let out = env.navak(&["skills", "list"]);

    assert_eq!(before.skills.len(), 1, "{before:?}");
    assert_eq!(before.skills[0].name, "pdf");
    assert_eq!(before.skills[0].state, "on");
    let settings =
        std::fs::read_to_string(env.home().join("claude").join("settings.json")).unwrap();
    assert!(settings.contains(r#""pdf": "off""#), "{settings}");
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("pdf") && text.contains("off"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_requests_are_refused_before_anything_is_read_or_downloaded() {
    let mut env = skills_env("skills-refuse");
    env.start_engine().await;
    let client = env.client().await;

    let relative = client
        .skills_list(Some("work".to_owned()))
        .await
        .unwrap_err();
    let repo = client
        .skills_preview(PreviewSkill {
            repo: "../../etc".to_owned(),
            skill: Some("x".to_owned()),
            path: None,
            commit: None,
            cwd: None,
        })
        .await
        .unwrap_err();
    let path = client
        .skills_preview(PreviewSkill {
            repo: "owner/repo".to_owned(),
            skill: None,
            path: Some("skills/../../x".to_owned()),
            commit: None,
            cwd: None,
        })
        .await
        .unwrap_err();
    let unknown = client
        .skills_install(InstallSkill {
            preview_id: "nope".to_owned(),
            hash: "h".to_owned(),
            agent: AgentKind::Claude,
            scope: SkillScope::User,
            cwd: None,
            overwrite: false,
            accept_risks: true,
        })
        .await
        .unwrap_err();
    // The catalog address does not answer: the search fails as unavailable, quickly.
    let search = client.skills_search("pdf".to_owned()).await.unwrap_err();

    let code = |e: &navak_ipc::ClientError| match e {
        navak_ipc::ClientError::Rpc(err) => err.code.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(code(&relative), ErrorCode::BadRequest);
    assert_eq!(code(&repo), ErrorCode::BadRequest);
    assert_eq!(code(&path), ErrorCode::BadRequest);
    assert_eq!(code(&unknown), ErrorCode::NotFound);
    assert_eq!(code(&search), ErrorCode::Unavailable);
    assert!(!env.home().join("claude").join("settings.json").exists());
}
