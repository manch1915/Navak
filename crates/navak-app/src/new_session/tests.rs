use navak_core::model::{
    AgentCapabilities, ModelInfo, ProjectId, Session, SessionOrigin, SessionState,
};

use super::*;

fn folders() -> Vec<(String, String)> {
    vec![
        ("C:\\work\\tide-web".to_owned(), "tide-web".to_owned()),
        ("C:\\work\\navak".to_owned(), "navak".to_owned()),
        // The same folder twice (a project and the home folder) shows once.
        ("C:\\work\\tide-web".to_owned(), "tide-web".to_owned()),
        (String::new(), "nameless".to_owned()),
    ]
}

fn list(agent: AgentKind, source: ModelsSource, note: Option<&str>) -> ModelList {
    ModelList {
        provider: None,
        agent,
        source,
        fetched_at: None,
        note: note.map(str::to_owned),
        models: if source == ModelsSource::Cli {
            vec![ModelInfo {
                value: "m".to_owned(),
                display_name: None,
                resolved_model: None,
                description: None,
                effort_levels: Vec::new(),
            }]
        } else {
            Vec::new()
        },
    }
}

fn session(agent: AgentKind, cwd: &str) -> Session {
    Session {
        provider: None,
        failure: None,
        id: SessionId("new".to_owned()),
        agent,
        agent_session_id: None,
        project_id: ProjectId(1),
        cwd: cwd.to_owned(),
        title: String::new(),
        state: SessionState::Asleep,
        class: SessionClass::Interactive,
        origin: SessionOrigin::Navak,
        model: None,
        effort: None,
        permission_mode: None,
        transcript_path: None,
        last_error: None,
        created_at: 0,
        last_activity_at: 0,
        queued: 0,
        mcp_profile: None,
        custom_title: None,
        pinned: false,
        archived: false,
        unread_since: None,
        worktree: None,
        handoff_from: None,
    }
}

/// The request of `asks` that does `op`.
fn asked(asks: &[PanelRequest], op: &PanelOp) -> RequestId {
    asks.iter()
        .find(|ask| &ask.op == op)
        .map(|ask| ask.request)
        .expect("asked")
}

#[test]
fn starting_asks_for_the_agents_and_each_agent_s_models() {
    let mut model = NewSession::new();
    let asks = model.start(folders(), Some("C:\\work\\navak"));
    let ops: Vec<PanelOp> = asks.iter().map(|ask| ask.op.clone()).collect();
    assert_eq!(
        ops,
        [
            PanelOp::Agents,
            PanelOp::Models(AgentKind::Claude),
            PanelOp::Models(AgentKind::Codex),
            PanelOp::ProvidersList,
        ]
    );
    assert!(asks.iter().all(|ask| NewSession::owns(ask.request)));
    assert_eq!(model.step(), &Step::Agent);
    assert!(
        model
            .agents()
            .iter()
            .all(|row| row.availability == Availability::Checking)
    );
    // The tide-web session's folder first, each folder once, none empty.
    let paths: Vec<&str> = model.folders().iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["C:\\work\\navak", "C:\\work\\tide-web"]);
}

#[test]
fn an_agent_the_engine_did_not_find_is_listed_greyed_and_cannot_be_chosen() {
    let mut model = NewSession::new();
    let asks = model.start(folders(), None);
    let codex = asked(&asks, &PanelOp::Models(AgentKind::Codex));
    let missing = list(
        AgentKind::Codex,
        ModelsSource::BuiltIn,
        Some("Codex could not be asked (the CLI was not found); its default model is used"),
    );
    assert_eq!(
        model.on_answer(codex, Ok(PanelReply::Models(Box::new(missing)))),
        Answered::Agents
    );
    let row = model.agents()[1];
    assert_eq!(row.agent, AgentKind::Codex);
    assert_eq!(row.availability, Availability::Missing(Missing::NotFound));
    assert_eq!(
        model.choose_agent(AgentKind::Codex),
        AgentChoice::Refused(Missing::NotFound)
    );
    assert_eq!(model.step(), &Step::Agent);
    // The same answer again changes nothing.
    assert_eq!(
        model.on_answer(codex, Ok(PanelReply::Agents(Vec::new()))),
        Answered::Nothing
    );
}

#[test]
fn availability_is_read_from_the_engine_s_note() {
    assert_eq!(
        availability_of(&list(AgentKind::Codex, ModelsSource::Cli, None)),
        Availability::Ready
    );
    assert_eq!(
        availability_of(&list(
            AgentKind::Claude,
            ModelsSource::BuiltIn,
            Some("built-in list; the CLI could not be asked (the CLI did not start)")
        )),
        Availability::Missing(Missing::NotStarted)
    );
    // The CLI did not answer in time: it is there, only slow.
    assert_eq!(
        availability_of(&list(
            AgentKind::Codex,
            ModelsSource::BuiltIn,
            Some("Codex could not be asked (the CLI did not answer in time)")
        )),
        Availability::Ready
    );
}

#[test]
fn an_agent_the_engine_does_not_list_cannot_start_a_session() {
    let mut model = NewSession::new();
    let asks = model.start(folders(), None);
    let agents = asked(&asks, &PanelOp::Agents);
    let only_claude = vec![AgentInfo {
        cli_found: None,
        cli_problem: None,
        name: None,
        command: None,
        unguarded: None,
        agent: AgentKind::Claude,
        capabilities: AgentCapabilities::default(),
    }];
    assert_eq!(
        model.on_answer(agents, Ok(PanelReply::Agents(only_claude))),
        Answered::Agents
    );
    // Its CLI answering later does not make it runnable.
    let codex = asked(&asks, &PanelOp::Models(AgentKind::Codex));
    let ready = list(AgentKind::Codex, ModelsSource::Cli, None);
    model.on_answer(codex, Ok(PanelReply::Models(Box::new(ready))));
    assert_eq!(
        model.choose_agent(AgentKind::Codex),
        AgentChoice::Refused(Missing::NotRun)
    );
}

#[test]
fn an_agent_still_being_asked_about_goes_on_to_the_folders() {
    let mut model = NewSession::new();
    model.start(folders(), None);
    assert_eq!(model.choose_agent(AgentKind::Codex), AgentChoice::Folders);
    assert_eq!(model.step(), &Step::Folder(AgentKind::Codex));
    model.back();
    assert_eq!(model.step(), &Step::Agent);
}

#[test]
fn a_folder_creates_a_session_of_the_chosen_agent_with_its_default_mode() {
    let mut model = NewSession::new();
    model.start(folders(), None);
    assert_eq!(
        model.choose_folder("C:\\work\\navak", []),
        None,
        "no agent yet"
    );
    model.choose_agent(AgentKind::Codex);
    let call = model
        .choose_folder("C:\\work\\navak", [])
        .expect("the call");
    let PanelOp::Create(new) = &call.op else {
        panic!("{call:?}");
    };
    assert_eq!(new.agent, AgentKind::Codex);
    assert_eq!(new.cwd, "C:\\work\\navak");
    assert_eq!(new.permission_mode, None);
    assert_eq!(new.class, SessionClass::Interactive);
    assert!(matches!(model.step(), Step::Creating { .. }));
    let created = session(AgentKind::Codex, "C:\\work\\navak");
    assert_eq!(
        model.on_answer(call.request, Ok(PanelReply::Created(Box::new(created)))),
        Answered::Created(SessionId("new".to_owned()))
    );
    assert_eq!(model.step(), &Step::Closed);
    assert_eq!(model.to_open(), Some(&SessionId("new".to_owned())));
    model.opened();
    assert_eq!(model.to_open(), None);
}

#[test]
fn a_refused_creation_goes_back_to_the_folders_with_the_reason() {
    let mut model = NewSession::new();
    model.start(folders(), None);
    model.choose_agent(AgentKind::Claude);
    let call = model
        .choose_folder("C:\\work\\tide-web", [])
        .expect("the call");
    assert_eq!(
        model.on_answer(call.request, Err(ActionError::Rejected)),
        Answered::Failed(ActionError::Rejected)
    );
    assert_eq!(model.step(), &Step::Folder(AgentKind::Claude));
    assert_eq!(model.error(), Some(ActionError::Rejected));
    assert_eq!(model.to_open(), None);
    // Another folder clears the reason.
    model.choose_folder("C:\\work\\navak", []);
    assert_eq!(model.error(), None);
}

#[test]
fn a_new_start_drops_the_answers_of_the_last_one_but_not_a_creation() {
    let mut model = NewSession::new();
    let first = model.start(folders(), None);
    let again = model.start(folders(), None);
    model.choose_agent(AgentKind::Claude);
    let call = model
        .choose_folder("C:\\work\\tide-web", [])
        .expect("the call");
    let stale = asked(&first, &PanelOp::Models(AgentKind::Codex));
    let missing = list(
        AgentKind::Codex,
        ModelsSource::BuiltIn,
        Some("Codex could not be asked (the CLI was not found)"),
    );
    assert_eq!(
        model.on_answer(stale, Ok(PanelReply::Models(Box::new(missing)))),
        Answered::Nothing
    );
    assert!(again.iter().all(|ask| ask.request != stale));
    // The session asked for before still opens.
    let created = session(AgentKind::Claude, "C:\\work\\tide-web");
    assert!(matches!(
        model.on_answer(call.request, Ok(PanelReply::Created(Box::new(created)))),
        Answered::Created(_)
    ));
    assert_eq!(model.step(), &Step::Closed);
}

#[test]
fn closing_the_palette_drops_the_new_session() {
    let mut model = NewSession::new();
    model.start(folders(), None);
    model.choose_agent(AgentKind::Codex);
    model.cancel();
    assert_eq!(model.step(), &Step::Closed);
    assert_eq!(model.choose_folder("C:\\work\\tide-web", []), None);
}

fn listed(id: &str, agent: AgentKind, folder: &str) -> Listed {
    Listed {
        id: SessionId(id.to_owned()),
        agent,
        folder: Some(folder.to_owned()),
    }
}

/// A Codex creation in `C:\work\navak` sent while `old` was listed.
fn creating() -> (NewSession, RequestId) {
    let mut model = NewSession::new();
    model.start(folders(), None);
    model.choose_agent(AgentKind::Codex);
    let call = model
        .choose_folder("C:\\work\\navak", [SessionId("old".to_owned())])
        .expect("the call");
    (model, call.request)
}

#[test]
fn an_unknown_creation_is_looked_for_in_the_list_before_any_new_one() {
    let (mut model, request) = creating();
    assert_eq!(
        model.on_answer(request, Err(ActionError::Unknown)),
        Answered::Verify,
        "an unknown outcome was taken for a failure"
    );
    assert!(model.unsure());
    // Choosing the folder again sends nothing while the list is checked.
    assert_eq!(model.choose_folder("C:\\work\\navak", []), None);
    // The engine did create it: the list shows it, and it opens.
    let shown = [
        listed("old", AgentKind::Codex, "C:\\work\\navak"),
        listed("other", AgentKind::Claude, "C:\\work\\navak"),
        listed("made", AgentKind::Codex, "C:\\work\\navak"),
    ];
    assert_eq!(
        model.reconcile(shown, true),
        Answered::Created(SessionId("made".to_owned()))
    );
    assert_eq!(model.to_open(), Some(&SessionId("made".to_owned())));
    assert_eq!(model.step(), &Step::Closed);
    assert!(!model.unsure());
}

#[test]
fn an_unknown_creation_the_list_does_not_show_may_be_tried_again() {
    let (mut model, request) = creating();
    model.on_answer(request, Err(ActionError::Unknown));
    let shown = || [listed("old", AgentKind::Codex, "C:\\work\\navak")];
    // The list is not current yet: wait.
    assert_eq!(model.reconcile(shown(), false), Answered::Nothing);
    assert_eq!(model.choose_folder("C:\\work\\navak", []), None);
    // Current and without it: back to the folders, saying so.
    assert_eq!(
        model.reconcile(shown(), true),
        Answered::Failed(ActionError::Unknown)
    );
    assert_eq!(model.step(), &Step::Folder(AgentKind::Codex));
    assert_eq!(model.error(), Some(ActionError::Unknown));
    // It shows up late, before another try: it opens.
    let late = [
        listed("old", AgentKind::Codex, "C:\\work\\navak"),
        listed("late", AgentKind::Codex, "C:\\work\\navak"),
    ];
    assert_eq!(
        model.reconcile(late, true),
        Answered::Created(SessionId("late".to_owned()))
    );
}

#[test]
fn starting_again_while_a_creation_is_under_way_sends_no_second_one() {
    let (mut model, request) = creating();
    let asks = model.start(folders(), None);
    assert!(
        asks.iter().all(|ask| !matches!(ask.op, PanelOp::Create(_))),
        "{asks:?}"
    );
    model.choose_agent(AgentKind::Codex);
    assert_eq!(
        model.choose_folder("C:\\work\\navak", []),
        None,
        "a second creation went out while the first was under way"
    );
    // The same after an unknown outcome, while the list is checked.
    model.on_answer(request, Err(ActionError::Unknown));
    model.start(folders(), None);
    model.choose_agent(AgentKind::Codex);
    assert_eq!(model.choose_folder("C:\\work\\navak", []), None);
}

fn info(agent: AgentKind, cli_found: Option<bool>, cli_problem: Option<CliProblem>) -> AgentInfo {
    AgentInfo {
        agent,
        capabilities: AgentCapabilities::default(),
        cli_found,
        cli_problem,
        name: None,
        command: None,
        unguarded: None,
    }
}

#[test]
fn the_engine_s_word_on_the_cli_decides_over_the_note_of_the_model_list() {
    let mut model = NewSession::new();
    let asks = model.start(folders(), None);
    let agents = asked(&asks, &PanelOp::Agents);
    let codex = asked(&asks, &PanelOp::Models(AgentKind::Codex));
    let claude = asked(&asks, &PanelOp::Models(AgentKind::Claude));
    let listed = vec![
        info(AgentKind::Claude, Some(true), None),
        info(AgentKind::Codex, Some(false), Some(CliProblem::NotFound)),
    ];
    assert_eq!(
        model.on_answer(agents, Ok(PanelReply::Agents(listed))),
        Answered::Agents
    );
    assert_eq!(
        model.agents()[1].availability,
        Availability::Missing(Missing::NotFound)
    );
    assert_eq!(model.agents()[0].availability, Availability::Ready);
    // A model list arriving later changes nothing, whatever its note says.
    let plain = list(AgentKind::Codex, ModelsSource::BuiltIn, None);
    assert_eq!(
        model.on_answer(codex, Ok(PanelReply::Models(Box::new(plain)))),
        Answered::Nothing
    );
    let noted = list(
        AgentKind::Claude,
        ModelsSource::BuiltIn,
        Some("Claude Code could not be asked (the CLI was not found)"),
    );
    assert_eq!(
        model.on_answer(claude, Ok(PanelReply::Models(Box::new(noted)))),
        Answered::Nothing
    );
    assert_eq!(
        model.choose_agent(AgentKind::Codex),
        AgentChoice::Refused(Missing::NotFound)
    );
    assert_eq!(model.choose_agent(AgentKind::Claude), AgentChoice::Folders);
}

#[test]
fn the_engine_s_word_on_the_cli_overrides_a_note_that_came_first() {
    let mut model = NewSession::new();
    let asks = model.start(folders(), None);
    let agents = asked(&asks, &PanelOp::Agents);
    let codex = asked(&asks, &PanelOp::Models(AgentKind::Codex));
    let noted = list(
        AgentKind::Codex,
        ModelsSource::BuiltIn,
        Some("Codex could not be asked (the CLI was not found)"),
    );
    model.on_answer(codex, Ok(PanelReply::Models(Box::new(noted))));
    assert_eq!(
        model.agents()[1].availability,
        Availability::Missing(Missing::NotFound)
    );
    let listed = vec![
        info(AgentKind::Claude, None, None),
        info(AgentKind::Codex, Some(true), None),
    ];
    assert_eq!(
        model.on_answer(agents, Ok(PanelReply::Agents(listed))),
        Answered::Agents
    );
    assert_eq!(model.agents()[1].availability, Availability::Ready);
}

#[test]
fn a_configured_path_that_leads_nowhere_and_an_unknown_problem_are_named() {
    let path = info(
        AgentKind::Codex,
        Some(false),
        Some(CliProblem::ConfiguredPathMissing),
    );
    assert_eq!(
        availability_of_cli(&path),
        Some(Availability::Missing(Missing::PathMissing))
    );
    let other = info(AgentKind::Codex, Some(false), Some(CliProblem::Other));
    assert_eq!(
        availability_of_cli(&other),
        Some(Availability::Missing(Missing::NotFound))
    );
    // An engine older than 1.15 does not say: the note decides.
    assert_eq!(
        availability_of_cli(&info(AgentKind::Codex, None, None)),
        None
    );
}

#[test]
fn without_the_cli_fields_the_note_still_decides() {
    let mut model = NewSession::new();
    let asks = model.start(folders(), None);
    let agents = asked(&asks, &PanelOp::Agents);
    let codex = asked(&asks, &PanelOp::Models(AgentKind::Codex));
    let listed = vec![
        info(AgentKind::Claude, None, None),
        info(AgentKind::Codex, None, None),
    ];
    assert_eq!(
        model.on_answer(agents, Ok(PanelReply::Agents(listed))),
        Answered::Nothing
    );
    let noted = list(
        AgentKind::Codex,
        ModelsSource::BuiltIn,
        Some("Codex could not be asked (the CLI was not found)"),
    );
    assert_eq!(
        model.on_answer(codex, Ok(PanelReply::Models(Box::new(noted)))),
        Answered::Agents
    );
    assert_eq!(
        model.agents()[1].availability,
        Availability::Missing(Missing::NotFound)
    );
}

#[test]
fn a_repository_is_offered_a_worktree_and_another_folder_is_not() {
    use crate::commands::model::Choice;
    let mut model = NewSession::new();
    model.start(folders(), None);
    // A folder outside the list is not taken.
    assert!(model.set_repos(vec![
        "C:\\work\\navak".to_owned(),
        "C:\\elsewhere".to_owned()
    ]));
    assert!(!model.set_repos(vec!["C:\\work\\navak".to_owned()]));
    assert!(model.is_repo("C:\\work\\navak"));
    assert!(!model.is_repo("C:\\elsewhere"));
    let corpus = super::view::folder_corpus(crate::i18n::Language::English.strings(), &model);
    let rows: Vec<_> = corpus
        .entries
        .iter()
        .filter(|entry| matches!(entry.choice, Choice::WorktreeFolder(_)))
        .collect();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].title.contains("navak"));
    model.choose_agent(AgentKind::Claude);
    assert_eq!(model.choose_worktree_folder("C:\\work\\tide-web", []), None);
    let call = model
        .choose_worktree_folder("C:\\work\\navak", [])
        .expect("the call");
    let PanelOp::CreateInWorktree(new, worktree) = &call.op else {
        panic!("{call:?}");
    };
    assert_eq!(new.cwd, "C:\\work\\navak");
    assert_eq!(**worktree, navak_ipc::NewWorktree::default());
    assert!(model.busy());
}

#[test]
fn a_folder_inside_a_working_tree_is_a_repository() {
    let root = tempfile::tempdir().expect("a temporary folder");
    let inner = root.path().join("repo").join("src");
    std::fs::create_dir_all(&inner).expect("folders");
    assert!(!repository_folder(&inner));
    std::fs::create_dir(root.path().join("repo").join(".git")).expect(".git");
    assert!(repository_folder(&inner));
    // A worktree's `.git` is a file.
    let other = root.path().join("wt");
    std::fs::create_dir(&other).expect("folder");
    std::fs::write(other.join(".git"), "gitdir: elsewhere").expect(".git file");
    assert!(repository_folder(&other));
}

#[test]
fn the_agents_are_checked_without_starting_a_new_session() {
    let mut model = NewSession::new();
    let asks = model.check_agents();
    assert_eq!(*model.step(), Step::Closed, "no new session under way");
    assert!(!model.no_agent_can_start(), "still asking");
    let agents = asked(&asks, &PanelOp::Agents);
    let missing = vec![
        info(AgentKind::Claude, Some(false), Some(CliProblem::NotFound)),
        info(AgentKind::Codex, Some(false), None),
    ];
    assert_eq!(
        model.on_answer(agents, Ok(PanelReply::Agents(missing))),
        Answered::Agents
    );
    assert!(model.no_agent_can_start());
}

/// The check runs by itself when the window opens on its empty state: a
/// model list is read from a process of the agent's CLI the engine starts,
/// so asking for one would start an agent nobody asked for.
#[test]
fn checking_the_agents_starts_no_agent_process() {
    let mut model = NewSession::new();
    let asks = model.check_agents();
    let ops: Vec<&PanelOp> = asks.iter().map(|ask| &ask.op).collect();
    assert_eq!(ops, [&PanelOp::Agents], "only the engine's agent list");
}

/// An engine older than protocol 1.15 does not say whether a CLI is there;
/// the check does not wait for an answer that will not come.
#[test]
fn a_check_the_engine_cannot_answer_leaves_the_agents_ready() {
    let mut model = NewSession::new();
    let asks = model.check_agents();
    let agents = asked(&asks, &PanelOp::Agents);
    let unstated = vec![
        info(AgentKind::Claude, None, None),
        info(AgentKind::Codex, None, None),
    ];
    assert_eq!(
        model.on_answer(agents, Ok(PanelReply::Agents(unstated))),
        Answered::Agents
    );
    assert!(
        model
            .agents()
            .iter()
            .all(|row| row.availability == Availability::Ready),
        "{:?}",
        model.agents()
    );
    assert!(!model.no_agent_can_start());
}

#[test]
fn every_agent_row_says_whether_it_can_start() {
    let strings = crate::i18n::Language::Russian.strings();
    let mut model = NewSession::new();
    let asks = model.check_agents();
    let agents = asked(&asks, &PanelOp::Agents);
    let listed = vec![
        info(AgentKind::Claude, Some(true), None),
        info(AgentKind::Codex, Some(false), Some(CliProblem::NotFound)),
    ];
    let _ = model.on_answer(agents, Ok(PanelReply::Agents(listed)));
    let corpus = super::view::agent_corpus(strings, &model);
    // The row of another agent (ACP) follows the agents.
    let rows: Vec<(&str, bool)> = corpus
        .entries
        .iter()
        .filter(|entry| matches!(entry.choice, crate::commands::model::Choice::Agent(_)))
        .map(|entry| (entry.detail.as_str(), entry.inert))
        .collect();
    assert_eq!(
        rows,
        [
            (strings.agents.ready, false),
            (strings.agents.not_found, true)
        ]
    );
}

#[test]
fn no_check_runs_while_a_new_session_is_under_way() {
    let mut model = NewSession::new();
    let _ = model.start(folders(), None);
    assert!(model.check_agents().is_empty());
    assert_eq!(*model.step(), Step::Agent);
}

fn provider_list() -> Box<navak_ipc::ProviderList> {
    use navak_core::provider::{LimitsData, ProviderId, ProviderKind, ProviderState};
    let custom = navak_ipc::ProviderInfo {
        id: ProviderId::parse("p-relay").expect("a provider id"),
        name: "relay".to_owned(),
        kind: ProviderKind::Custom,
        runtime: AgentKind::Claude,
        compat: None,
        base_url: None,
        has_key: true,
        key_version: Some("0000000000000001".to_owned()),
        key_target: None,
        models: vec![ModelInfo {
            value: "relay-large".to_owned(),
            display_name: None,
            resolved_model: None,
            description: None,
            effort_levels: Vec::new(),
        }],
        default_model: Some("relay-large".to_owned()),
        state: ProviderState::connected(),
        capabilities: AgentCapabilities::default(),
        limits: LimitsData::default(),
        reviewer: false,
        revision: 1,
        spec: None,
    };
    Box::new(navak_ipc::ProviderList {
        providers: vec![custom],
        default: ProviderId::parse("p-relay").expect("a provider id"),
    })
}

/// Starts a new session and answers its provider list with `list`.
fn started_with_providers(list: Option<Box<navak_ipc::ProviderList>>) -> NewSession {
    let mut model = NewSession::new();
    let asks = model.start(folders(), None);
    let providers = asks
        .iter()
        .find(|ask| matches!(ask.op, PanelOp::ProvidersList))
        .expect("the providers are asked for")
        .request;
    let outcome = match list {
        Some(list) => Ok(PanelReply::Providers(list)),
        None => Err(ActionError::Failed),
    };
    model.on_answer(providers, outcome);
    model
}

fn created_call(model: &mut NewSession) -> NewSessionCall {
    let request = model
        .choose_folder("C:\\work\\tide-web", Vec::new())
        .expect("the creation goes");
    match request.op {
        PanelOp::Create(call) => *call,
        other => panic!("not a creation: {other:?}"),
    }
}

#[test]
fn a_connected_custom_provider_is_chosen_before_the_folder() {
    let mut model = started_with_providers(Some(provider_list()));
    assert_eq!(
        model.choose_agent(AgentKind::Claude),
        AgentChoice::Providers
    );
    assert_eq!(model.step(), &Step::Provider(AgentKind::Claude));
    // The default provider is first, the own sign-in after it.
    assert_eq!(model.provider_options().len(), 2);
    assert!(model.choose_provider(0));
    assert_eq!(model.step(), &Step::Folder(AgentKind::Claude));
    let call = created_call(&mut model);
    assert_eq!(
        call.provider.as_ref().map(|id| id.as_str()),
        Some("p-relay")
    );
    assert_eq!(call.model.as_deref(), Some("relay-large"));
}

#[test]
fn the_own_sign_in_row_sends_no_provider() {
    let mut model = started_with_providers(Some(provider_list()));
    model.choose_agent(AgentKind::Claude);
    assert!(model.choose_provider(1));
    let call = created_call(&mut model);
    assert_eq!(call.provider, None);
    assert_eq!(call.model, None);
}

#[test]
fn an_unread_provider_list_goes_straight_to_the_folders() {
    let mut model = started_with_providers(None);
    assert_eq!(model.choose_agent(AgentKind::Claude), AgentChoice::Folders);
    let call = created_call(&mut model);
    assert_eq!(call.provider, None);
}

#[test]
fn codex_skips_the_provider_step() {
    let mut model = started_with_providers(Some(provider_list()));
    assert_eq!(model.choose_agent(AgentKind::Codex), AgentChoice::Folders);
    assert!(!model.choose_provider(0));
}

#[test]
fn codex_without_a_subscription_can_start_with_a_connected_responses_model() {
    use navak_core::provider::{Compat, ProviderId, ProviderKind, ProviderStatus};
    let mut list = provider_list();
    let custom = &mut list.providers[0];
    custom.runtime = AgentKind::Codex;
    custom.compat = Some(Compat::OpenAiResponses);
    let mut builtin = custom.clone();
    builtin.id = ProviderId::builtin(AgentKind::Codex);
    builtin.kind = ProviderKind::Builtin;
    builtin.state.status = ProviderStatus::SignedOut;
    list.providers.push(builtin);
    let mut unavailable = list.clone();
    unavailable.providers[0].state.status = ProviderStatus::Unavailable;
    assert!(matches!(
        started_with_providers(Some(unavailable)).choose_agent(AgentKind::Codex),
        AgentChoice::Refused(Missing::SignedOut)
    ));

    let mut model = started_with_providers(Some(list));
    assert_eq!(model.choose_agent(AgentKind::Codex), AgentChoice::Providers);
    assert_eq!(model.provider_options().len(), 1);
    assert!(model.choose_provider(0));
    let call = created_call(&mut model);
    assert_eq!(call.agent, AgentKind::Codex);
    assert_eq!(
        call.provider.as_ref().map(ProviderId::as_str),
        Some("p-relay")
    );
    assert_eq!(call.model.as_deref(), Some("relay-large"));
}

#[test]
fn back_from_the_providers_forgets_the_choice() {
    let mut model = started_with_providers(Some(provider_list()));
    model.choose_agent(AgentKind::Claude);
    model.choose_provider(0);
    model.back();
    assert_eq!(model.step(), &Step::Agent);
    assert!(model.provider_chosen().is_none());
}

#[test]
fn another_agent_is_checked_by_its_command_added_and_chosen_with_its_own_id() {
    let mut model = NewSession::new();
    let _ = model.start(folders(), None);
    assert!(model.other_agent());
    assert_eq!(*model.step(), Step::AddAgent);
    assert!(model.acp_submit("  ").is_none());
    let check = model.acp_submit("opencode acp").unwrap();
    assert_eq!(check.op, PanelOp::AcpCheck("opencode acp".to_owned()));
    let opencode = AgentKind::parse("opencode").unwrap();
    let checked = navak_ipc::AcpChecked {
        name: Some("OpenCode".to_owned()),
        version: None,
        images: true,
        resume: false,
        id: opencode,
        runs_unasked: true,
    };
    let answered = model.on_answer(check.request, Ok(PanelReply::AcpChecked(Box::new(checked))));
    assert_eq!(answered, Answered::AcpChecked);
    let shown = std::time::Instant::now();
    model.acp_shown(shown);
    // A second Enter on the command only checks it again; a held key landing on the
    // «add» row as it appears adds nothing; the owner's later move to it adds.
    let again = model.acp_submit("opencode acp").unwrap();
    assert_eq!(again.op, PanelOp::AcpCheck("opencode acp".to_owned()));
    let checked = navak_ipc::AcpChecked {
        name: Some("OpenCode".to_owned()),
        version: None,
        images: true,
        resume: false,
        id: opencode,
        runs_unasked: true,
    };
    let _ = model.on_answer(again.request, Ok(PanelReply::AcpChecked(Box::new(checked))));
    model.acp_shown(shown);
    assert!(model.acp_add("opencode acp", shown).is_none());
    assert!(model.acp_add("other acp", shown + ACP_ADD_SETTLE).is_none());
    let add = model
        .acp_add("opencode acp", shown + ACP_ADD_SETTLE)
        .unwrap();
    assert_eq!(add.op, PanelOp::AcpAdd("opencode acp".to_owned()));
    let mut added = info(opencode, Some(true), None);
    added.name = Some("OpenCode".to_owned());
    let answered = model.on_answer(add.request, Ok(PanelReply::AgentAdded(Box::new(added))));

    assert_eq!(answered, Answered::AcpAdded(opencode));
    assert_eq!(*model.step(), Step::Folder(opencode));
    assert_eq!(model.name_of(opencode), Some("OpenCode"));
    let call = model.choose_folder("C:\\work\\navak", Vec::new()).unwrap();
    let PanelOp::Create(new) = call.op else {
        panic!("{:?}", call.op);
    };
    assert_eq!(new.agent, opencode);
}

#[test]
fn a_command_that_fails_its_check_is_offered_again() {
    let mut model = NewSession::new();
    let _ = model.start(folders(), None);
    assert!(model.other_agent());
    let check = model.acp_submit("nope").unwrap();
    let answered = model.on_answer(check.request, Err(ActionError::Failed));
    assert_eq!(
        (answered, model.acp()),
        (Answered::AcpChecked, &AcpState::Failed)
    );
    assert!(
        model.acp_submit("nope").is_some(),
        "checked again, not added"
    );
}
