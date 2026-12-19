use navak_core::model::{AgentCapabilities, AgentKind};
use navak_core::provider::{
    AuthHeader, CheckOutcome, Compat, LimitsData, ModelSource, ProviderId, ProviderKind,
    ProviderModel, ProviderOptions, ProviderProblem, ProviderSpec, ProviderState, ProviderStatus,
};
use navak_ipc::{ProviderCheck, ProviderDeletion, ProviderInfo, ProviderList, ProviderSaved};

use super::*;

const KEY: &str = "sample-key-0123456789";

fn id(text: &str) -> ProviderId {
    ProviderId::parse(text).expect("a provider id")
}

fn builtin(agent: AgentKind, status: ProviderStatus) -> ProviderInfo {
    ProviderInfo {
        id: ProviderId::builtin(agent),
        name: format!("{agent:?}"),
        kind: ProviderKind::Builtin,
        runtime: agent,
        compat: None,
        base_url: None,
        has_key: false,
        key_version: None,
        key_target: None,
        models: Vec::new(),
        default_model: None,
        state: ProviderState {
            status,
            problem: None,
            checked_at: None,
            resume_at: None,
        },
        capabilities: AgentCapabilities::default(),
        limits: LimitsData::default(),
        reviewer: false,
        revision: 0,
        spec: None,
    }
}

fn spec() -> ProviderSpec {
    ProviderSpec {
        id: id("p-ledger"),
        name: "ledger-app relay".to_owned(),
        compat: Compat::Anthropic,
        base_url: "https://llm.ledger-app.test/anthropic".to_owned(),
        auth: AuthHeader::XApiKey,
        models: vec![model("ledger-small"), model("ledger-large")],
        main_model: "ledger-large".to_owned(),
        fast_model: Some("ledger-small".to_owned()),
        subagent_model: None,
        models_url: None,
        options: ProviderOptions {
            simple_system_prompt: true,
            ..ProviderOptions::default()
        },
        reviewer: false,
        revision: 7,
        created_at: 1,
        updated_at: 2,
    }
}

fn model(id: &str) -> ProviderModel {
    ProviderModel {
        id: id.to_owned(),
        display_name: Some(format!("{id} shown")),
        context_window: Some(200_000),
        effort_levels: Vec::new(),
        images: None,
        source: ModelSource::Api,
    }
}

fn custom() -> ProviderInfo {
    let spec = spec();
    ProviderInfo {
        id: spec.id.clone(),
        name: spec.name.clone(),
        kind: ProviderKind::Custom,
        runtime: AgentKind::Claude,
        compat: Some(Compat::Anthropic),
        base_url: Some(spec.base_url.clone()),
        has_key: true,
        key_version: Some("0000000000000001".to_owned()),
        key_target: None,
        models: Vec::new(),
        default_model: Some(spec.main_model.clone()),
        state: ProviderState {
            status: ProviderStatus::LimitReached,
            problem: Some(ProviderProblem::RateLimited),
            checked_at: None,
            resume_at: None,
        },
        capabilities: AgentCapabilities::default(),
        limits: LimitsData::default(),
        reviewer: false,
        revision: spec.revision,
        spec: Some(Box::new(spec)),
    }
}

fn list() -> ProviderList {
    ProviderList {
        providers: vec![
            builtin(AgentKind::Claude, ProviderStatus::Connected),
            builtin(AgentKind::Codex, ProviderStatus::SignedOut),
            custom(),
        ],
        default: ProviderId::builtin(AgentKind::Claude),
    }
}

/// A board with the list read.
fn loaded() -> ProvidersBoard {
    let mut board = ProvidersBoard::new();
    let ask = board.read().expect("a read");
    assert_eq!(ask.op, PanelOp::ProvidersList);
    let answered = board.on_answer(ask.request, Ok(PanelReply::Providers(Box::new(list()))));
    assert!(answered.calls.is_empty());
    board
}

fn call(effect: Effect) -> PanelRequest {
    match effect {
        Effect::Call(request) => request,
        other => panic!("expected a call, got {other:?}"),
    }
}

fn draft() -> Draft {
    Draft {
        name: " Office relay ".to_owned(),
        url: "https://relay.ledger-app.test/anthropic".to_owned(),
        key: KEY.to_owned(),
        models: "big-model, small-model\nbig-model".to_owned(),
    }
}

#[test]
fn requests_are_owned_by_the_providers_only() {
    let mut board = ProvidersBoard::new();
    let ask = board.read().expect("a read");
    assert!(ProvidersBoard::owns(ask.request));
    const { assert!(crate::rules::RULES_REQUESTS < PROVIDERS_REQUESTS) };
    assert!(!ProvidersBoard::owns(RequestId(
        crate::rules::RULES_REQUESTS + 1
    )));
    assert!(!ProvidersBoard::owns(RequestId(
        crate::engine::TERMINAL_REQUESTS
    )));
}

#[test]
fn the_list_offers_a_check_and_default_for_each_and_edit_delete_for_custom_ones() {
    let board = loaded();
    let claude = ProviderId::builtin(AgentKind::Claude);
    let codex = ProviderId::builtin(AgentKind::Codex);
    let ledger = id("p-ledger");
    assert_eq!(
        board.options(),
        vec![
            Opt::Check(claude),
            Opt::SignIn(AgentKind::Claude),
            Opt::Check(codex.clone()),
            Opt::SignIn(AgentKind::Codex),
            Opt::MakeDefault(codex),
            Opt::Check(ledger.clone()),
            Opt::MakeDefault(ledger.clone()),
            Opt::Edit(ledger.clone()),
            Opt::Delete(ledger),
            Opt::Add,
        ]
    );
}

#[test]
fn a_second_read_asked_during_one_goes_after_it() {
    let mut board = ProvidersBoard::new();
    let first = board.read().expect("a read");
    assert_eq!(board.read(), None);
    let answered = board.on_answer(first.request, Ok(PanelReply::Providers(Box::new(list()))));
    assert_eq!(answered.calls.len(), 1);
}

#[test]
fn an_old_engine_shows_no_providers_and_offers_nothing() {
    let mut board = ProvidersBoard::new();
    let ask = board.read().expect("a read");
    board.on_answer(
        ask.request,
        Ok(PanelReply::ProvidersRefused(ProviderRefusal::Unsupported)),
    );
    assert_eq!(board.load(), &Load::Unsupported);
    assert!(board.options().is_empty());
}

#[test]
fn a_failed_read_offers_to_read_again() {
    let mut board = ProvidersBoard::new();
    let ask = board.read().expect("a read");
    board.on_answer(ask.request, Err(ActionError::Unavailable));
    assert_eq!(board.load(), &Load::Failed(ActionError::Unavailable));
    assert_eq!(board.options().first(), Some(&Opt::Retry));
    assert!(matches!(board.activate(&Opt::Retry), Effect::Call(_)));
}

#[test]
fn a_check_runs_once_at_a_time_and_its_outcome_stays_with_the_provider() {
    let mut board = loaded();
    let ledger = id("p-ledger");
    let ask = call(board.activate(&Opt::Check(ledger.clone())));
    assert_eq!(
        ask.op,
        PanelOp::ProvidersTest(Box::new(ProviderTarget {
            id: Some(ledger.clone()),
            draft: None
        }))
    );
    assert_eq!(board.check(&ledger), Some(&Check::Running));
    assert_eq!(board.activate(&Opt::Check(ledger.clone())), Effect::None);
    let outcome = ProviderCheck {
        outcome: CheckOutcome::BadKey,
        http_status: Some(401),
        model: None,
        latency_ms: Some(120),
    };
    let answered = board.on_answer(
        ask.request,
        Ok(PanelReply::ProviderCheck(Box::new(outcome.clone()))),
    );
    assert_eq!(board.check(&ledger), Some(&Check::Done(outcome)));
    // The engine may know the provider better after a check.
    assert_eq!(answered.calls.len(), 1);
    assert_eq!(answered.calls[0].op, PanelOp::ProvidersList);
}

#[test]
fn making_a_provider_the_default_rereads_the_list() {
    let mut board = loaded();
    let codex = ProviderId::builtin(AgentKind::Codex);
    let ask = call(board.activate(&Opt::MakeDefault(codex.clone())));
    assert_eq!(ask.op, PanelOp::ProvidersSetDefault(codex.clone()));
    assert!(board.defaulting(&codex));
    let answered = board.on_answer(ask.request, Ok(PanelReply::Done));
    assert!(!board.defaulting(&codex));
    assert_eq!(answered.calls[0].op, PanelOp::ProvidersList);
}

#[test]
fn deleting_counts_first_and_deletes_only_on_the_users_word() {
    let mut board = loaded();
    let ledger = id("p-ledger");
    let count = call(board.activate(&Opt::Delete(ledger.clone())));
    assert_eq!(
        count.op,
        PanelOp::ProvidersDelete {
            id: ledger.clone(),
            confirm: false
        }
    );
    let counts = ProviderDeletion {
        sessions: 2,
        tasks: 1,
        deleted: false,
    };
    board.on_answer(count.request, Ok(PanelReply::ProviderDeletion(counts)));
    assert_eq!(board.deleting().and_then(|d| d.counts), Some(counts));
    assert!(
        board
            .options()
            .contains(&Opt::ConfirmDelete(ledger.clone()))
    );
    assert!(!board.options().contains(&Opt::Edit(ledger.clone())));

    let delete = call(board.activate(&Opt::ConfirmDelete(ledger.clone())));
    assert_eq!(
        delete.op,
        PanelOp::ProvidersDelete {
            id: ledger,
            confirm: true
        }
    );
    let answered = board.on_answer(
        delete.request,
        Ok(PanelReply::ProviderDeletion(ProviderDeletion {
            deleted: true,
            ..counts
        })),
    );
    assert!(board.deleting().is_none());
    assert_eq!(answered.calls[0].op, PanelOp::ProvidersList);
}

#[test]
fn keeping_a_provider_drops_the_question_without_a_call() {
    let mut board = loaded();
    let ledger = id("p-ledger");
    let _ = board.activate(&Opt::Delete(ledger.clone()));
    assert_eq!(board.activate(&Opt::KeepIt(ledger)), Effect::None);
    assert!(board.deleting().is_none());
}

#[test]
fn the_form_marks_every_problem_and_goes_to_the_first_field() {
    let mut board = loaded();
    assert_eq!(
        board.activate(&Opt::Add),
        Effect::FormOpened(Draft::default())
    );
    let effect = board.save(&Draft {
        name: String::new(),
        url: "ftp://relay.test".to_owned(),
        key: String::new(),
        models: " , ".to_owned(),
    });
    assert_eq!(effect, Effect::Focus(Field::Name));
    let form = board.form().expect("the form");
    assert_eq!(
        form.problems,
        vec![
            Problem::NameEmpty,
            Problem::UrlScheme,
            Problem::KeyRequired,
            Problem::ModelsEmpty
        ]
    );
}

#[test]
fn an_address_that_carries_a_key_is_refused_before_it_leaves() {
    let form = Form::default();
    let mut text = draft();
    text.url = "https://relay.test/v1?key=sk-secret".to_owned();
    let problems = form.request(&text).expect_err("refused");
    assert_eq!(problems, vec![Problem::UrlSecret(AddressRefusal::Query)]);
}

#[test]
fn a_new_provider_goes_out_with_its_models_in_order_and_runs_on_claude_code() {
    let mut board = loaded();
    let _ = board.activate(&Opt::Add);
    let ask = call(board.save(&draft()));
    let PanelOp::ProvidersSave(save) = ask.op else {
        panic!("a save");
    };
    assert_eq!(save.id, None);
    assert_eq!(save.name, "Office relay");
    assert_eq!(save.compat, Compat::Anthropic);
    assert_eq!(save.main_model, "big-model");
    assert_eq!(
        save.models
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["big-model", "small-model"]
    );
    assert_eq!(save.key.as_ref().map(|key| key.expose()), Some(KEY));
}

#[test]
fn selecting_codex_saves_a_responses_provider() {
    let mut board = loaded();
    let _ = board.activate(&Opt::Add);
    let _ = board.activate(&Opt::Api(Compat::OpenAiResponses));
    let ask = call(board.save(&draft()));
    let PanelOp::ProvidersSave(save) = ask.op else {
        panic!("a save");
    };
    assert_eq!(save.compat, Compat::OpenAiResponses);
}

#[test]
fn the_keyboard_reaches_the_api_choices_after_the_models_and_before_save() {
    let mut board = loaded();
    let _ = board.activate(&Opt::Add);
    let options = board.options();
    let at = board
        .index_of(&Opt::Field(Field::Models))
        .expect("the models field");
    assert_eq!(
        &options[at + 1..],
        &[
            Opt::Api(Compat::Anthropic),
            Opt::Api(Compat::OpenAiResponses),
            Opt::Save,
            Opt::CheckDraft,
            Opt::Cancel
        ]
    );
    let _ = board.activate(&options[at + 2]);
    assert_eq!(
        board.form().expect("open form").compat(),
        Compat::OpenAiResponses
    );
    let _ = board.close_form();
    let _ = board.activate(&Opt::Edit(id("p-ledger")));
    assert!(!board.options().iter().any(|opt| matches!(opt, Opt::Api(_))));
    let _ = board.activate(&Opt::Api(Compat::OpenAiResponses));
    assert_eq!(board.form().expect("edit form").compat(), Compat::Anthropic);
}

#[test]
fn editing_keeps_what_the_form_does_not_show_and_the_stored_key() {
    let mut board = loaded();
    let effect = board.activate(&Opt::Edit(id("p-ledger")));
    let Effect::FormOpened(initial) = effect else {
        panic!("the form opens");
    };
    // Never a key in the fields, the default model first.
    assert_eq!(initial.key, "");
    assert_eq!(initial.models, "ledger-large, ledger-small");
    let ask = call(board.save(&initial));
    let PanelOp::ProvidersSave(save) = ask.op else {
        panic!("a save");
    };
    assert_eq!(save.id, Some(id("p-ledger")));
    assert_eq!(save.expected_revision, Some(7));
    assert_eq!(save.auth, AuthHeader::XApiKey);
    assert!(save.options.simple_system_prompt);
    assert_eq!(save.fast_model.as_deref(), Some("ledger-small"));
    assert_eq!(
        save.models[1].display_name.as_deref(),
        Some("ledger-small shown")
    );
    assert!(
        save.key.is_none(),
        "an empty key field keeps the stored key"
    );
}

#[test]
fn a_saved_form_closes_and_the_list_is_read_again() {
    let mut board = loaded();
    let _ = board.activate(&Opt::Add);
    let ask = call(board.save(&draft()));
    let saved = ProviderSaved {
        provider: custom(),
        live_sessions: 0,
    };
    let answered = board.on_answer(ask.request, Ok(PanelReply::ProviderSaved(Box::new(saved))));
    assert!(answered.form_closed);
    assert!(board.form().is_none());
    assert_eq!(answered.calls[0].op, PanelOp::ProvidersList);
}

#[test]
fn a_refused_save_keeps_the_form_open_with_the_engines_words() {
    let mut board = loaded();
    let _ = board.activate(&Opt::Add);
    let ask = call(board.save(&draft()));
    let refusal = ProviderRefusal::Refused("base_url: the host is not allowed".to_owned());
    let answered = board.on_answer(
        ask.request,
        Ok(PanelReply::ProvidersRefused(refusal.clone())),
    );
    assert!(!answered.form_closed);
    assert_eq!(board.form().and_then(|f| f.refusal.clone()), Some(refusal));
    // Saving again is possible.
    assert!(matches!(board.save(&draft()), Effect::Call(_)));
}

#[test]
fn a_draft_check_sends_the_draft_and_an_unchanged_stored_one_by_id() {
    let mut board = loaded();
    let _ = board.activate(&Opt::Add);
    let ask = call(board.check_draft(&draft()));
    let PanelOp::ProvidersTest(target) = ask.op else {
        panic!("a test");
    };
    assert!(target.id.is_none() && target.draft.is_some());

    let mut board = loaded();
    let Effect::FormOpened(initial) = board.activate(&Opt::Edit(id("p-ledger"))) else {
        panic!("the form opens");
    };
    let ask = call(board.check_draft(&initial));
    assert_eq!(
        ask.op,
        PanelOp::ProvidersTest(Box::new(ProviderTarget {
            id: Some(id("p-ledger")),
            draft: None
        }))
    );
}

#[test]
fn the_key_shows_nowhere_in_debug_output() {
    let mut board = loaded();
    let _ = board.activate(&Opt::Add);
    let text = draft();
    assert!(!format!("{text:?}").contains(KEY));
    let ask = call(board.save(&text));
    assert!(!format!("{ask:?}").contains(KEY), "{ask:?}");
    assert!(!format!("{board:?}").contains(KEY));
    let check = call(board.check_draft(&text));
    assert!(!format!("{check:?}").contains(KEY), "{check:?}");
}

#[test]
fn the_form_offers_its_fields_and_buttons_and_cancel_closes_it() {
    let mut board = loaded();
    let _ = board.activate(&Opt::Add);
    assert_eq!(
        board.options(),
        vec![
            Opt::Field(Field::Name),
            Opt::Field(Field::Url),
            Opt::Field(Field::Key),
            Opt::Field(Field::Models),
            Opt::Api(Compat::Anthropic),
            Opt::Api(Compat::OpenAiResponses),
            Opt::Save,
            Opt::CheckDraft,
            Opt::Cancel,
        ]
    );
    assert_eq!(board.close_form(), Effect::FormClosed);
    assert_eq!(board.options().last(), Some(&Opt::Add));
}

#[test]
fn models_split_at_commas_and_lines_without_repeats() {
    assert_eq!(parse_models(" a, b;\nc ,a,, "), ["a", "b", "c"]);
    assert!(parse_models(" \n ").is_empty());
}

#[test]
fn fields_go_round() {
    for field in Field::ALL {
        assert_eq!(field.next().previous(), field);
    }
    assert_eq!(Field::Models.next(), Field::Name);
}

#[test]
fn every_state_has_a_tone() {
    assert_eq!(tone(ProviderStatus::Connected), Tone::Good);
    assert_eq!(tone(ProviderStatus::LimitReached), Tone::Attention);
    assert_eq!(tone(ProviderStatus::Unavailable), Tone::Bad);
    assert_eq!(check_tone(CheckOutcome::Ok), Tone::Good);
    assert_eq!(check_tone(CheckOutcome::BadKey), Tone::Bad);
}

#[test]
fn plain_http_reaches_only_this_computer() {
    let form = Form::default();
    for url in [
        "http://10.23.42.17/v1",
        "http://relay.ledger-app.test/anthropic",
        "HTTP://192.168.1.20:8080",
        "http://localhost.ledger-app.test",
        "http://[2001:db8::1]/v1",
    ] {
        let problems = form
            .request(&Draft {
                url: url.to_owned(),
                ..draft()
            })
            .err()
            .unwrap_or_default();
        assert!(problems.contains(&Problem::UrlInsecure), "{url}");
    }
    for url in [
        "http://localhost:8080/v1",
        "http://LOCALHOST",
        "http://127.0.0.1:4000",
        "http://127.8.9.10/anthropic",
        "http://[::1]:9000/v1",
        "https://10.23.42.17/v1",
    ] {
        let request = form.request(&Draft {
            url: url.to_owned(),
            ..draft()
        });
        assert!(request.is_ok(), "{url}: {request:?}");
    }
}

#[test]
fn a_save_cancelled_midway_still_reads_the_list_again() {
    let mut board = loaded();
    let _ = board.activate(&Opt::Add);
    let ask = call(board.save(&draft()));
    assert_eq!(board.close_form(), Effect::FormClosed);
    let saved = ProviderSaved {
        provider: custom(),
        live_sessions: 0,
    };
    let answered = board.on_answer(ask.request, Ok(PanelReply::ProviderSaved(Box::new(saved))));
    assert_eq!(
        answered.calls.iter().map(|c| &c.op).collect::<Vec<_>>(),
        [&PanelOp::ProvidersList]
    );
    assert!(board.form().is_none());
    // A refused save read again too: the engine may have stored part of it.
    let _ = board.on_answer(
        answered.calls[0].request,
        Ok(PanelReply::Providers(Box::new(list()))),
    );
    let _ = board.activate(&Opt::Add);
    let ask = call(board.save(&draft()));
    let _ = board.close_form();
    let answered = board.on_answer(ask.request, Err(ActionError::Unavailable));
    assert_eq!(
        answered.calls.iter().map(|c| &c.op).collect::<Vec<_>>(),
        [&PanelOp::ProvidersList]
    );
    // The same answer twice reads nothing more.
    assert!(
        board
            .on_answer(ask.request, Err(ActionError::Unavailable))
            .calls
            .is_empty()
    );
}

#[test]
fn a_change_made_elsewhere_reads_the_list_again() {
    let changed = navak_ipc::Event::ProvidersChanged {
        provider: Box::new(custom()),
    };
    let removed = navak_ipc::Event::ProvidersRemoved { id: id("p-ledger") };
    assert!(ProvidersBoard::wants(&changed));
    assert!(ProvidersBoard::wants(&removed));
    assert!(!ProvidersBoard::wants(&navak_ipc::Event::RulesChanged {
        ids: Vec::new()
    }));
    // Never shown: nothing to bring up to date.
    let mut idle = ProvidersBoard::new();
    assert_eq!(idle.on_event(&changed), None);
    let mut board = loaded();
    let ask = board.on_event(&removed).expect("a read");
    assert_eq!(ask.op, PanelOp::ProvidersList);
    // Another while it runs: once more after it.
    assert_eq!(board.on_event(&changed), None);
    let answered = board.on_answer(ask.request, Ok(PanelReply::Providers(Box::new(list()))));
    assert_eq!(answered.calls.len(), 1);
}

fn acp(name: &str, command: Option<&str>, unguarded: Option<bool>) -> AgentInfo {
    AgentInfo {
        agent: AgentKind::parse(&name.to_ascii_lowercase()).expect("an agent id"),
        capabilities: AgentCapabilities::default(),
        cli_found: Some(true),
        cli_problem: None,
        name: Some(name.to_owned()),
        command: command.map(str::to_owned),
        unguarded,
    }
}

/// A board with the providers and these added agents read.
fn with_agents(agents: Vec<AgentInfo>) -> ProvidersBoard {
    let mut board = loaded();
    let ask = board.read_agents().expect("a read of the agents");
    assert_eq!(ask.op, PanelOp::Agents);
    let mut listed = vec![AgentInfo {
        agent: AgentKind::Claude,
        capabilities: AgentCapabilities::default(),
        cli_found: Some(true),
        cli_problem: None,
        name: None,
        command: None,
        unguarded: None,
    }];
    listed.extend(agents);
    board.on_answer(ask.request, Ok(PanelReply::Agents(listed)));
    board
}

#[test]
fn sign_in_opens_the_clis_own_login_and_says_where_to_finish() {
    let mut list = list();
    list.providers[1].state =
        ProviderState::with_problem(ProviderStatus::NotInstalled, ProviderProblem::CliNotFound);
    let mut board = ProvidersBoard::new();
    let ask = board.read().expect("a read");
    board.on_answer(ask.request, Ok(PanelReply::Providers(Box::new(list))));

    // Only a CLI that is there can sign in; a custom provider has a key instead.
    let offered: Vec<_> = board
        .options()
        .into_iter()
        .filter(|opt| matches!(opt, Opt::SignIn(_)))
        .collect();
    assert_eq!(offered, vec![Opt::SignIn(AgentKind::Claude)]);

    assert_eq!(
        board.activate(&Opt::SignIn(AgentKind::Claude)),
        Effect::SignIn(AgentKind::Claude)
    );
    board.sign_in_opened(AgentKind::Claude, Ok(()));
    assert_eq!(
        board.sign_in_note(),
        Some(SignInNote::Opened(AgentKind::Claude))
    );
    board.sign_in_opened(AgentKind::Claude, Err(sign_in::SignInError::TestRun));
    assert_eq!(
        board.sign_in_note(),
        Some(SignInNote::Skipped(AgentKind::Claude))
    );
}

#[test]
fn added_agents_are_listed_with_their_mark_and_only_the_owner_removes_one() {
    let owners = acp("OpenCode", Some("opencode acp"), Some(true));
    let anyones = acp("Gemini", None, Some(false));
    let (opencode, gemini) = (owners.agent, anyones.agent);
    let mut board = with_agents(vec![owners, anyones]);

    assert_eq!(
        board.agents().len(),
        2,
        "the built-in agents are not listed twice"
    );
    assert_eq!(agent_state(&board.agents()[1]), AgentState::NotAllowed);
    let options = board.options();
    assert!(options.contains(&Opt::CheckAgent(opencode)));
    assert!(options.contains(&Opt::RemoveAgent(opencode)));
    assert!(options.contains(&Opt::CheckAgent(gemini)));
    assert!(
        !options.contains(&Opt::RemoveAgent(gemini)),
        "no command: not the owner"
    );
    assert!(
        board.summary().contains("opencode:Ready:unguarded"),
        "{}",
        board.summary()
    );

    // Removal asks first, then calls once, then reads the agents again.
    assert_eq!(board.activate(&Opt::RemoveAgent(opencode)), Effect::None);
    assert!(board.options().contains(&Opt::ConfirmRemoveAgent(opencode)));
    let remove = call(board.activate(&Opt::ConfirmRemoveAgent(opencode)));
    assert_eq!(remove.op, PanelOp::AcpRemove(opencode));
    assert_eq!(
        board.activate(&Opt::ConfirmRemoveAgent(opencode)),
        Effect::None
    );
    let answered = board.on_answer(remove.request, Ok(PanelReply::AgentRemoved(true)));
    assert_eq!(answered.calls.len(), 1);
    assert_eq!(answered.calls[0].op, PanelOp::Agents);
    assert!(board.removing().is_none());
}

/// A machine without `codex`: Codex reads as not connected, never as an error, offers
/// nothing that needs it, and a new session of Claude Code goes on as before.
#[test]
fn a_machine_without_codex_shows_it_not_connected_and_claude_works() {
    let mut list = list();
    list.providers.truncate(2);
    list.providers[1].state =
        ProviderState::with_problem(ProviderStatus::NotInstalled, ProviderProblem::CliNotFound);
    let mut board = ProvidersBoard::new();
    let ask = board.read().expect("a read");
    board.on_answer(
        ask.request,
        Ok(PanelReply::Providers(Box::new(list.clone()))),
    );

    let codex = &board.providers()[1];
    assert_eq!(
        tone(codex.state.status),
        Tone::Quiet,
        "not installed is not a warning"
    );
    let s = &crate::i18n::Language::English.strings().providers;
    let line = crate::settings_view::providers::provider_state_line(
        s,
        &codex.state,
        0,
        &jiff::tz::TimeZone::UTC,
    );
    assert!(!line.to_lowercase().contains("error"), "{line}");
    assert!(
        board.summary().contains("codex:not_installed"),
        "{}",
        board.summary()
    );
    assert!(!board.options().contains(&Opt::SignIn(AgentKind::Codex)));
    assert!(
        !board
            .options()
            .contains(&Opt::MakeDefault(ProviderId::builtin(AgentKind::Codex)))
    );

    let mut new = crate::new_session::NewSession::new();
    let asks = new.start([("C:\\work".to_owned(), "work".to_owned())], None);
    for ask in asks {
        let reply = match ask.op {
            PanelOp::Agents => PanelReply::Agents(
                [(AgentKind::Claude, true), (AgentKind::Codex, false)]
                    .into_iter()
                    .map(|(agent, found)| AgentInfo {
                        agent,
                        capabilities: agent.capabilities(),
                        cli_found: Some(found),
                        cli_problem: (!found).then_some(navak_ipc::CliProblem::NotFound),
                        name: None,
                        command: None,
                        unguarded: None,
                    })
                    .collect(),
            ),
            PanelOp::ProvidersList => PanelReply::Providers(Box::new(list.clone())),
            _ => continue,
        };
        new.on_answer(ask.request, Ok(reply));
    }
    assert_eq!(
        new.choose_agent(AgentKind::Codex),
        crate::new_session::AgentChoice::Refused(crate::new_session::Missing::NotFound)
    );
    assert_eq!(
        new.choose_agent(AgentKind::Claude),
        crate::new_session::AgentChoice::Folders
    );
    assert!(new.choose_folder("C:\\work", []).is_some());
}

/// A CLI that is there but not signed in is shown greyed with the reason in a new
/// session, not offered as if it worked.
#[test]
fn a_signed_out_agent_cannot_start_a_new_session() {
    let mut new = crate::new_session::NewSession::new();
    let asks = new.start([("C:\\work".to_owned(), "work".to_owned())], None);
    for ask in asks {
        let reply = match ask.op {
            PanelOp::Agents => PanelReply::Agents(
                [AgentKind::Claude, AgentKind::Codex]
                    .into_iter()
                    .map(|agent| AgentInfo {
                        agent,
                        capabilities: agent.capabilities(),
                        cli_found: Some(true),
                        cli_problem: None,
                        name: None,
                        command: None,
                        unguarded: None,
                    })
                    .collect(),
            ),
            // `list()` has Codex signed out.
            PanelOp::ProvidersList => PanelReply::Providers(Box::new(list())),
            _ => continue,
        };
        new.on_answer(ask.request, Ok(reply));
    }
    let codex = new
        .agents()
        .iter()
        .find(|row| row.agent == AgentKind::Codex)
        .map(|row| row.availability);
    assert_eq!(
        codex,
        Some(crate::new_session::Availability::Missing(
            crate::new_session::Missing::SignedOut
        ))
    );
    assert_eq!(
        new.choose_agent(AgentKind::Codex),
        crate::new_session::AgentChoice::Refused(crate::new_session::Missing::SignedOut)
    );
    assert_ne!(
        new.choose_agent(AgentKind::Claude),
        crate::new_session::AgentChoice::Refused(crate::new_session::Missing::SignedOut)
    );
}
