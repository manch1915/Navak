use navak_core::mcp::Profile;
use navak_core::model::{
    AgentCapabilities, ProjectId, SessionClass, SessionOrigin, SessionState, SettingsApplied,
};
use navak_ipc::ModelsSource;

use super::*;
use crate::engine::SwitchSnapshot;

fn id() -> SessionId {
    SessionId("s1".to_owned())
}

fn account(name: &str, id: &str, status: ProviderStatus) -> ProviderInfo {
    serde_json::from_value(serde_json::json!({
        "id":id, "name":name, "kind":if id.starts_with("p-") { "custom" } else { "builtin" },
        "runtime":"claude","compat":"anthropic","state":{"status":status},"default_model":"main"
    }))
    .unwrap()
}

fn account_menu(state: SessionState) -> (Switches, ProviderInfo) {
    let mut session = row(AgentKind::Claude);
    session.state = state;
    session.agent_session_id = Some("previous-turn".to_owned());
    let mut switches = loaded(session);
    let remote = account("Team account", "p-team", ProviderStatus::Connected);
    switches.providers = Some(vec![
        account("Claude Code", "claude", ProviderStatus::Connected),
        remote.clone(),
    ]);
    (switches, remote)
}

#[test]
fn an_existing_codex_thread_can_change_custom_accounts_but_needs_handoff_to_leave_its_home() {
    let mut session = row(AgentKind::Codex);
    session.state = SessionState::Asleep;
    session.provider = Some(ProviderId::parse("p-original").unwrap());
    session.agent_session_id = Some("existing-thread".to_owned());
    let mut switches = loaded(session);
    let mut local = account("Codex", "codex", ProviderStatus::Connected);
    local.runtime = AgentKind::Codex;
    let mut remote = account("Other account", "p-other", ProviderStatus::Connected);
    remote.runtime = AgentKind::Codex;
    remote.compat = Some(navak_core::provider::Compat::OpenAiResponses);
    switches.providers = Some(vec![local.clone(), remote.clone()]);
    assert_eq!(
        switches.move_blocked(&local.id),
        Some(Blocked::ProviderNeedsHandoff)
    );
    assert_eq!(switches.move_blocked(&remote.id), None);
}

#[test]
fn previewing_another_accounts_models_needs_a_separate_confirmed_choice() {
    let (mut switches, remote) = account_menu(SessionState::Asleep);
    let original = switches.open(Switch::Model).unwrap();
    assert_eq!(
        original.op,
        SwitchOp::AccountModels(AgentKind::Claude, ProviderId::builtin(AgentKind::Claude))
    );
    select(
        &mut switches,
        &RowKind::Provider {
            id: remote.id.clone(),
            name: remote.name.clone(),
        },
    );
    let preview = switches.pick().unwrap();
    assert_eq!(
        preview.op,
        SwitchOp::AccountModels(AgentKind::Claude, remote.id.clone())
    );
    switches.on_answer(
        original.request,
        Ok(SwitchReply::Models(Box::new(models()))),
    );
    assert_eq!(switches.menu().unwrap().status(), MenuStatus::Loading);
    let list = ModelList {
        provider: Some(remote.id.clone()),
        models: vec![ModelInfo {
            value: "other".to_owned(),
            ..Default::default()
        }],
        ..models()
    };
    switches.on_answer(preview.request, Ok(SwitchReply::Models(Box::new(list))));
    select(
        &mut switches,
        &RowKind::Model {
            value: "other".to_owned(),
            name: "other".to_owned(),
        },
    );
    assert_eq!(switches.pick(), None);
    assert_eq!(switches.pick_from(true), None);
    assert_eq!(switches.provider_label(), None);
    let change = switches.pick().unwrap();
    assert_eq!(
        change.op,
        SwitchOp::Move {
            provider: remote.id.clone(),
            model: "other".to_owned()
        }
    );
    let mut moved = row(AgentKind::Claude);
    moved.provider = Some(remote.id.clone());
    moved.model = Some("other".to_owned());
    moved.state = SessionState::Asleep;
    switches.on_answer(change.request, Ok(SwitchReply::Moved(Box::new(moved))));
    assert_eq!(switches.provider_label().as_deref(), Some("Team account"));
    let models_for_new = switches.open(Switch::Model).unwrap();
    assert_eq!(
        models_for_new.op,
        SwitchOp::AccountModels(AgentKind::Claude, remote.id.clone())
    );
    switches.on_answer(
        models_for_new.request,
        Ok(SwitchReply::Models(Box::new(ModelList {
            provider: Some(remote.id),
            ..models()
        }))),
    );
    select(
        &mut switches,
        &RowKind::Model {
            value: "sonnet".to_owned(),
            name: "Sonnet".to_owned(),
        },
    );
    assert_eq!(
        switches.pick().unwrap().op,
        SwitchOp::Configure(SessionSettings {
            model: Some("sonnet".to_owned()),
            ..Default::default()
        })
    );
}

#[test]
fn an_account_change_requires_the_session_to_sleep_but_keeps_its_history() {
    let (mut switches, remote) = account_menu(SessionState::Idle);
    let account_row = RowKind::Provider {
        id: remote.id,
        name: remote.name,
    };
    switches.open(Switch::Model);
    let blocked = |model: &Switches| {
        model
            .menu()
            .unwrap()
            .rows()
            .iter()
            .find(|row| row.kind == account_row)
            .unwrap()
            .blocked
    };
    assert_eq!(blocked(&switches), Some(Blocked::ProviderLive));
    switches.on_state(&id(), SessionState::Asleep);
    assert_eq!(blocked(&switches), None);
    assert!(switches.started());
}

#[test]
fn removing_the_account_being_previewed_restores_the_single_account_menu() {
    let (mut switches, remote) = account_menu(SessionState::Asleep);
    switches.open(Switch::Model);
    select(
        &mut switches,
        &RowKind::Provider {
            id: remote.id.clone(),
            name: remote.name,
        },
    );
    let preview = switches.pick().unwrap();
    switches.on_provider_event(&navak_ipc::Event::ProvidersRemoved { id: remote.id });
    switches.on_answer(preview.request, Ok(SwitchReply::Models(Box::new(models()))));
    assert!(switches.menu().is_none());
    let ask = switches.open_effort().unwrap();
    switches.on_answer(ask.request, Ok(SwitchReply::Models(Box::new(models()))));
    let menu = switches.menu().unwrap();
    assert!(
        !menu
            .rows()
            .iter()
            .any(|row| matches!(row.kind, RowKind::Provider { .. }))
    );
    assert_eq!(
        menu.rows()[menu.selected().unwrap()].kind,
        RowKind::Effort("high".to_owned())
    );
}

#[test]
fn a_changed_account_session_or_connection_should_drop_earlier_model_answers() {
    let (mut switches, remote) = account_menu(SessionState::Asleep);
    let old = switches.open(Switch::Model).unwrap();
    let mut other = row(AgentKind::Claude);
    other.provider = Some(remote.id.clone());
    switches.on_session_updated(&other, None);
    switches.on_answer(old.request, Ok(SwitchReply::Models(Box::new(models()))));
    assert!(switches.menu().is_none());
    let new = switches.open(Switch::Model).unwrap();
    assert_eq!(
        new.op,
        SwitchOp::AccountModels(AgentKind::Claude, remote.id)
    );
    switches.reread();
    switches.on_answer(new.request, Ok(SwitchReply::Models(Box::new(models()))));
    assert!(matches!(switches.models, Models::NotAsked));
    switches.set_session(
        Some(SessionId("different".to_owned())),
        Some(AgentKind::Codex),
    );
    switches.on_answer(old.request, Ok(SwitchReply::Moved(Box::new(other))));
    assert_eq!(switches.agent(), AgentKind::Codex);
    assert_eq!(switches.provider_label(), None);
}

fn row(agent: AgentKind) -> Session {
    Session {
        provider: None,
        failure: None,
        id: id(),
        agent,
        agent_session_id: None,
        project_id: ProjectId(1),
        cwd: String::new(),
        title: "t".to_owned(),
        state: SessionState::Idle,
        class: SessionClass::Interactive,
        origin: SessionOrigin::Navak,
        model: Some("sonnet".to_owned()),
        effort: Some("high".to_owned()),
        permission_mode: Some("auto".to_owned()),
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

fn agents() -> Vec<AgentInfo> {
    vec![
        AgentInfo {
            cli_found: None,
            cli_problem: None,
            name: None,
            command: None,
            unguarded: None,
            agent: AgentKind::Claude,
            capabilities: AgentKind::Claude.capabilities(),
        },
        AgentInfo {
            cli_found: None,
            cli_problem: None,
            name: None,
            command: None,
            unguarded: None,
            agent: AgentKind::Codex,
            capabilities: AgentCapabilities::default(),
        },
    ]
}

fn profiles() -> McpProfiles {
    McpProfiles {
        default_profile: "default".to_owned(),
        profiles: vec![
            Profile {
                name: "all".to_owned(),
                servers: Vec::new(),
            },
            Profile {
                name: "default".to_owned(),
                servers: Vec::new(),
            },
            Profile {
                name: "web".to_owned(),
                servers: Vec::new(),
            },
        ],
    }
}

fn models() -> ModelList {
    let model = |value: &str, name: &str, levels: &[&str]| ModelInfo {
        value: value.to_owned(),
        display_name: Some(name.to_owned()),
        resolved_model: None,
        description: None,
        effort_levels: levels.iter().map(|l| (*l).to_owned()).collect(),
    };
    ModelList {
        provider: None,
        agent: AgentKind::Claude,
        source: ModelsSource::Cli,
        fetched_at: None,
        note: None,
        models: vec![
            model("default", "Default", &["low", "high"]),
            model("sonnet", "Sonnet", &["low", "medium", "high"]),
            model("haiku", "Haiku", &[]),
        ],
    }
}

/// Switches of a read session `session`.
fn loaded(session: Session) -> Switches {
    let mut switches = Switches::new();
    let read = switches
        .set_session(Some(session.id.clone()), Some(session.agent))
        .expect("a read");
    assert_eq!(read.op, SwitchOp::Read);
    let snapshot = SwitchSnapshot {
        providers: None,
        session,
        live_settings: None,
        agents: agents(),
        profiles: Some(profiles()),
        modes: Vec::new(),
        outbox_unguarded: false,
    };
    assert_eq!(
        switches.on_answer(read.request, Ok(SwitchReply::Read(Box::new(snapshot)))),
        None
    );
    switches
}

/// The model menu open with the list read.
fn with_models(switches: &mut Switches) {
    let ask = switches
        .open(Switch::Model)
        .expect("the models are asked for");
    assert_eq!(ask.op, SwitchOp::Models(AgentKind::Claude));
    switches.on_answer(ask.request, Ok(SwitchReply::Models(Box::new(models()))));
}

fn select(switches: &mut Switches, kind: &RowKind) {
    let index = switches
        .menu()
        .and_then(|menu| menu.rows().iter().position(|row| &row.kind == kind))
        .expect("the row");
    switches.select_row(index);
}

fn configured(session: Session, applied: SettingsApplied) -> Result<SwitchReply, ActionError> {
    Ok(SwitchReply::Configured(Box::new(Configured {
        session: Box::new(session),
        applied,
    })))
}

#[test]
fn opening_a_session_reads_its_row_and_shows_the_engines_values() {
    let switches = loaded(row(AgentKind::Claude));
    assert!(switches.loaded());
    assert_eq!(
        switches.label(Switch::Model).value,
        LabelValue::Model(Some("sonnet".to_owned()))
    );
    assert_eq!(
        switches.label(Switch::Model).effort.as_deref(),
        Some("high")
    );
    assert_eq!(
        switches.label(Switch::Mode).value,
        LabelValue::Mode("auto".to_owned())
    );
    // No profile chosen: the engine's default one.
    assert_eq!(
        switches.label(Switch::Mcp).value,
        LabelValue::Profile(Some("default".to_owned()))
    );
}

#[test]
fn the_model_list_is_asked_for_once_when_its_menu_first_opens() {
    let mut switches = loaded(row(AgentKind::Claude));
    let ask = switches.open(Switch::Model).expect("asked");
    assert_eq!(switches.menu().map(Menu::status), Some(MenuStatus::Loading));
    switches.on_answer(ask.request, Ok(SwitchReply::Models(Box::new(models()))));
    let menu = switches.menu().expect("open");
    assert_eq!(menu.status(), MenuStatus::Ready);
    // The model's display name shows once the list knows it.
    assert_eq!(
        switches.label(Switch::Model).value,
        LabelValue::Model(Some("Sonnet".to_owned()))
    );
    switches.close();
    assert_eq!(switches.open(Switch::Model), None);
}

#[test]
fn the_model_menu_lists_the_current_models_effort_levels_after_the_models() {
    let mut switches = loaded(row(AgentKind::Claude));
    with_models(&mut switches);
    let kinds: Vec<RowKind> = switches
        .menu()
        .expect("open")
        .rows()
        .iter()
        .map(|row| row.kind.clone())
        .collect();
    assert_eq!(kinds.first(), Some(&RowKind::Heading(Heading::Models)));
    let effort = kinds
        .iter()
        .position(|kind| kind == &RowKind::Heading(Heading::Effort))
        .expect("effort heading");
    assert_eq!(
        &kinds[effort + 1..],
        &[
            RowKind::Effort("low".to_owned()),
            RowKind::Effort("medium".to_owned()),
            RowKind::Effort("high".to_owned()),
        ]
    );
    // The current model is highlighted when the menu opens.
    let menu = switches.menu().expect("open");
    let selected = menu.selected().expect("selected");
    assert!(menu.rows()[selected].current);
}

#[test]
fn the_effort_key_opens_the_model_menu_at_the_current_level() {
    let mut switches = loaded(row(AgentKind::Claude));
    with_models(&mut switches);
    switches.close();
    switches.open_effort();
    let menu = switches.menu().expect("open");
    let selected = menu.selected().expect("selected");
    assert_eq!(
        menu.rows()[selected].kind,
        RowKind::Effort("high".to_owned())
    );
}

#[test]
fn moving_through_a_menu_skips_headings_and_greyed_rows_and_wraps() {
    let mut switches = loaded(row(AgentKind::Claude));
    with_models(&mut switches);
    let menu = switches.menu().expect("open");
    let pickable = menu.rows().iter().filter(|row| row.pickable()).count();
    let start = menu.selected();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..pickable {
        switches.step(true);
        let menu = switches.menu().expect("open");
        let selected = menu.selected().expect("selected");
        assert!(menu.rows()[selected].pickable());
        seen.insert(selected);
    }
    // Every choosable row is reached and the walk comes round.
    assert_eq!(seen.len(), pickable);
    assert_eq!(switches.menu().and_then(Menu::selected), start);
    switches.step(false);
    switches.step(true);
    assert_eq!(switches.menu().and_then(Menu::selected), start);
}

#[test]
fn a_chosen_model_goes_to_the_engine_and_shows_only_once_it_answers() {
    let mut switches = loaded(row(AgentKind::Claude));
    with_models(&mut switches);
    select(
        &mut switches,
        &RowKind::Model {
            value: "haiku".to_owned(),
            name: "Haiku".to_owned(),
        },
    );
    let change = switches.pick().expect("a change");
    assert_eq!(
        change.op,
        SwitchOp::Configure(SessionSettings {
            model: Some("haiku".to_owned()),
            ..SessionSettings::default()
        })
    );
    assert!(switches.menu().is_none());
    let label = switches.label(Switch::Model);
    assert!(label.pending);
    // Not a guess: the engine's value until it answers.
    assert_eq!(label.value, LabelValue::Model(Some("Sonnet".to_owned())));
    let mut after = row(AgentKind::Claude);
    after.model = Some("haiku".to_owned());
    switches.on_answer(
        change.request,
        configured(
            after,
            SettingsApplied {
                model: Some(SettingApplied::Now),
                ..SettingsApplied::default()
            },
        ),
    );
    let label = switches.label(Switch::Model);
    assert!(!label.pending);
    assert_eq!(label.note, None);
    assert_eq!(label.value, LabelValue::Model(Some("Haiku".to_owned())));
}

#[test]
fn a_change_from_the_next_start_is_said_in_words() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("plan".to_owned()));
    let change = switches.pick().expect("a change");
    let mut after = row(AgentKind::Claude);
    after.permission_mode = Some("plan".to_owned());
    switches.on_answer(
        change.request,
        configured(
            after,
            SettingsApplied {
                permission_mode: Some(SettingApplied::NextStart),
                ..SettingsApplied::default()
            },
        ),
    );
    let label = switches.label(Switch::Mode);
    assert_eq!(label.note, Some(Note::NextStart));
    assert_eq!(label.value, LabelValue::Mode("plan".to_owned()));
}

#[test]
fn an_unanswered_change_is_said_to_be_maybe_in_effect() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("default".to_owned()));
    let change = switches.pick().expect("a change");
    let mut after = row(AgentKind::Claude);
    after.permission_mode = Some("default".to_owned());
    switches.on_answer(
        change.request,
        configured(
            after,
            SettingsApplied {
                permission_mode: Some(SettingApplied::Unknown),
                ..SettingsApplied::default()
            },
        ),
    );
    assert_eq!(switches.label(Switch::Mode).note, Some(Note::Unknown));
}

#[test]
fn a_new_mcp_profile_applies_when_the_session_wakes() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mcp);
    select(
        &mut switches,
        &RowKind::Profile {
            name: "web".to_owned(),
            servers: 0,
        },
    );
    let change = switches.pick().expect("a change");
    assert_eq!(
        change.op,
        SwitchOp::Configure(SessionSettings {
            mcp_profile: Some("web".to_owned()),
            ..SessionSettings::default()
        })
    );
    let mut after = row(AgentKind::Claude);
    after.mcp_profile = Some("web".to_owned());
    switches.on_answer(
        change.request,
        configured(
            after,
            SettingsApplied {
                mcp_profile: Some(SettingApplied::NextStart),
                ..SettingsApplied::default()
            },
        ),
    );
    let label = switches.label(Switch::Mcp);
    assert_eq!(label.note, Some(Note::OnWake));
    assert_eq!(label.value, LabelValue::Profile(Some("web".to_owned())));
}

#[test]
fn the_wake_note_should_go_once_the_session_has_slept_and_woken() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mcp);
    select(
        &mut switches,
        &RowKind::Profile {
            name: "web".to_owned(),
            servers: 0,
        },
    );
    let change = switches.pick().expect("a change");
    let mut after = row(AgentKind::Claude);
    after.mcp_profile = Some("web".to_owned());
    switches.on_answer(
        change.request,
        configured(
            after.clone(),
            SettingsApplied {
                mcp_profile: Some(SettingApplied::NextStart),
                ..SettingsApplied::default()
            },
        ),
    );
    // Still the same process: the note stays.
    switches.on_session_updated(&after, None);
    assert_eq!(switches.label(Switch::Mcp).note, Some(Note::OnWake));
    // The engine says a change of state with `session.state`, not with the row.
    switches.on_state(&id(), SessionState::Asleep);
    assert_eq!(switches.label(Switch::Mcp).note, Some(Note::OnWake));
    // Another session waking changes nothing here.
    switches.on_state(&SessionId("s2".to_owned()), SessionState::Waking);
    assert_eq!(switches.label(Switch::Mcp).note, Some(Note::OnWake));
    // A new process took the profile.
    switches.on_state(&id(), SessionState::Waking);
    assert_eq!(switches.label(Switch::Mcp).note, None);
    assert_eq!(
        switches.label(Switch::Mcp).value,
        LabelValue::Profile(Some("web".to_owned()))
    );
}

#[test]
fn a_failed_change_keeps_the_previous_value_and_says_why() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mcp);
    select(
        &mut switches,
        &RowKind::Profile {
            name: "web".to_owned(),
            servers: 0,
        },
    );
    let change = switches.pick().expect("a change");
    switches.on_answer(change.request, Err(ActionError::Rejected));
    let label = switches.label(Switch::Mcp);
    assert!(!label.pending);
    assert_eq!(label.note, Some(Note::Failed(ActionError::Rejected)));
    assert_eq!(label.value, LabelValue::Profile(Some("default".to_owned())));
    assert_eq!(switches.stored().mcp_profile, None);
    // It can be tried again.
    switches.open(Switch::Mcp);
    select(
        &mut switches,
        &RowKind::Profile {
            name: "web".to_owned(),
            servers: 0,
        },
    );
    assert!(switches.pick().is_some());
}

#[test]
fn nothing_goes_while_another_change_is_on_its_way() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("plan".to_owned()));
    assert!(switches.pick().is_some());
    switches.open(Switch::Mcp);
    select(
        &mut switches,
        &RowKind::Profile {
            name: "web".to_owned(),
            servers: 0,
        },
    );
    assert_eq!(switches.pick(), None);
    assert_eq!(
        switches.label(Switch::Mcp).note,
        Some(Note::Failed(ActionError::Busy))
    );
    // The first change is still the one on its way.
    assert_eq!(switches.pending().map(|p| p.field), Some(Field::Mode));
}

#[test]
fn the_current_value_changes_nothing() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("auto".to_owned()));
    assert_eq!(switches.pick(), None);
    assert!(switches.menu().is_none());
    assert!(switches.pending().is_none());
}

#[test]
fn running_without_permission_prompts_takes_a_second_press() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode(DANGEROUS_MODE.to_owned()));
    assert_eq!(switches.pick(), None);
    let menu = switches.menu().expect("still open");
    assert_eq!(menu.armed(), menu.selected());
    // Moving away disarms it.
    switches.step(true);
    switches.step(false);
    assert_eq!(switches.menu().and_then(Menu::armed), None);
    assert_eq!(switches.pick(), None);
    let change = switches.pick().expect("the second press");
    assert_eq!(
        change.op,
        SwitchOp::Configure(SessionSettings {
            permission_mode: Some(DANGEROUS_MODE.to_owned()),
            ..SessionSettings::default()
        })
    );
}

#[test]
fn a_value_the_agent_does_not_support_is_greyed_with_the_reason() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("plan".to_owned()));
    let change = switches.pick().expect("a change");
    switches.on_answer(
        change.request,
        configured(
            row(AgentKind::Claude),
            SettingsApplied {
                permission_mode: Some(SettingApplied::Unsupported),
                ..SettingsApplied::default()
            },
        ),
    );
    assert_eq!(switches.label(Switch::Mode).note, Some(Note::Unsupported));
    assert_eq!(
        switches.label(Switch::Mode).value,
        LabelValue::Mode("auto".to_owned())
    );
    switches.open(Switch::Mode);
    let plan = switches
        .menu()
        .expect("open")
        .rows()
        .iter()
        .find(|row| row.kind == RowKind::Mode("plan".to_owned()))
        .cloned()
        .expect("plan");
    assert_eq!(plan.blocked, Some(Blocked::Refused));
    select(&mut switches, &RowKind::Mode("plan".to_owned()));
    assert_eq!(switches.pick(), None);
}

/// A Codex session as the engine stores it: its preset, its own model.
fn codex_row(mode: Option<&str>) -> Session {
    let mut session = row(AgentKind::Codex);
    session.model = Some("gpt-codex".to_owned());
    session.effort = None;
    session.permission_mode = mode.map(str::to_owned);
    session
}

fn mode_rows(switches: &Switches) -> Vec<(String, Option<Blocked>)> {
    switches
        .menu()
        .expect("open")
        .rows()
        .iter()
        .filter_map(|row| match &row.kind {
            RowKind::Mode(mode) => Some((mode.clone(), row.blocked)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_codex_session_offers_the_three_presets_and_none_of_claude_s() {
    let mut switches = loaded(codex_row(None));
    // No preset stored: the engine's default, `auto`.
    assert_eq!(
        switches.label(Switch::Mode).value,
        LabelValue::Mode("auto".to_owned())
    );
    switches.open(Switch::Mode);
    assert_eq!(
        mode_rows(&switches),
        [
            ("read-only".to_owned(), None),
            ("auto".to_owned(), None),
            ("full-access".to_owned(), None),
        ]
    );
    select(&mut switches, &RowKind::Mode("read-only".to_owned()));
    let change = switches.pick().expect("a change");
    assert_eq!(
        change.op,
        SwitchOp::Configure(SessionSettings {
            permission_mode: Some("read-only".to_owned()),
            ..SessionSettings::default()
        })
    );
    // And a Claude session never gets the presets.
    let mut claude = loaded(row(AgentKind::Claude));
    claude.open(Switch::Mode);
    let modes: Vec<String> = mode_rows(&claude).into_iter().map(|(m, _)| m).collect();
    assert_eq!(modes, MODES.map(str::to_owned));
}

#[test]
fn a_codex_session_shows_no_mcp_switch_and_opens_no_profile_menu() {
    let mut switches = loaded(codex_row(None));
    assert_eq!(
        switches.shown(),
        &[Switch::Agent, Switch::Model, Switch::Mode]
    );
    assert_eq!(switches.open(Switch::Mcp), None);
    assert!(switches.menu().is_none());
    let claude = loaded(row(AgentKind::Claude));
    assert_eq!(claude.shown(), &Switch::ALL);
}

#[test]
fn full_access_takes_a_second_press_and_marks_the_session_while_stored() {
    let mut switches = loaded(codex_row(Some("auto")));
    assert!(!switches.full_access());
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("full-access".to_owned()));
    assert_eq!(switches.pick(), None, "one press only arms it");
    assert_eq!(
        switches.pick_from(true),
        None,
        "a held key is no second press"
    );
    let change = switches.pick().expect("the second press");
    assert!(!switches.full_access(), "not before the engine stored it");
    switches.on_answer(
        change.request,
        configured(
            codex_row(Some("full-access")),
            SettingsApplied {
                permission_mode: Some(SettingApplied::NextStart),
                ..SettingsApplied::default()
            },
        ),
    );
    assert!(switches.full_access());
    // Back to a stricter preset: the mark goes once the engine says so.
    switches.on_session_updated(&codex_row(Some("read-only")), None);
    assert!(!switches.full_access());
    // `bypassPermissions` of Claude Code gets the same mark, also from an
    // engine without `modes.list`.
    let mut claude = row(AgentKind::Claude);
    claude.permission_mode = Some(DANGEROUS_MODE.to_owned());
    assert!(loaded(claude).full_access());
}

fn mode(name: &str, danger: ModeDanger, default: bool) -> ModeInfo {
    ModeInfo {
        name: name.to_owned(),
        description: format!("what {name} does"),
        danger,
        default,
    }
}

/// The engine's mode lists of both agents, as `modes.list` gives them.
fn engine_modes() -> Vec<ModeList> {
    vec![
        ModeList {
            agent: AgentKind::Claude,
            modes: vec![
                mode("plan", ModeDanger::Safe, false),
                mode("default", ModeDanger::Safe, true),
                mode("acceptEdits", ModeDanger::Elevated, false),
                mode("auto", ModeDanger::Elevated, false),
                mode("bypassPermissions", ModeDanger::Dangerous, false),
            ],
        },
        ModeList {
            agent: AgentKind::Codex,
            modes: vec![
                mode("read-only", ModeDanger::Safe, false),
                mode("auto", ModeDanger::Elevated, true),
                mode("full-access", ModeDanger::Dangerous, false),
                // A mode and a danger a newer engine names.
                mode("yolo", ModeDanger::Unknown, false),
            ],
        },
    ]
}

/// Switches of `session` read from an engine that lists the modes.
fn loaded_with_modes(session: Session) -> Switches {
    let mut switches = Switches::new();
    let read = switches
        .set_session(Some(session.id.clone()), Some(session.agent))
        .expect("a read");
    let snapshot = SwitchSnapshot {
        providers: None,
        session,
        live_settings: None,
        agents: agents(),
        profiles: Some(profiles()),
        modes: engine_modes(),
        outbox_unguarded: false,
    };
    switches.on_answer(read.request, Ok(SwitchReply::Read(Box::new(snapshot))));
    switches
}

#[test]
fn the_mode_menu_comes_from_the_engine_s_list() {
    let mut switches = loaded_with_modes(codex_row(None));
    // The engine's default when none is stored.
    assert_eq!(switches.mode(), "auto");
    switches.open(Switch::Mode);
    let modes: Vec<String> = mode_rows(&switches).into_iter().map(|(m, _)| m).collect();
    assert_eq!(modes, ["read-only", "auto", "full-access", "yolo"]);
    assert_eq!(
        switches
            .mode_info("yolo")
            .map(|info| info.description.as_str()),
        Some("what yolo does")
    );
    assert_eq!(switches.mode_info("plan"), None, "not a Codex mode");
}

#[test]
fn a_dangerous_mode_of_either_agent_takes_two_presses_by_the_engine_s_danger() {
    for (session, dangerous) in [
        (row(AgentKind::Claude), "bypassPermissions"),
        (codex_row(Some("auto")), "full-access"),
        // A danger this build does not know counts as dangerous.
        (codex_row(Some("auto")), "yolo"),
    ] {
        let mut switches = loaded_with_modes(session);
        switches.open(Switch::Mode);
        select(&mut switches, &RowKind::Mode(dangerous.to_owned()));
        assert_eq!(switches.pick(), None, "{dangerous}: one press only arms it");
        assert!(switches.menu().is_some_and(|m| m.armed().is_some()));
        let change = switches.pick().expect("the second press");
        assert_eq!(
            change.op,
            SwitchOp::Configure(SessionSettings {
                permission_mode: Some(dangerous.to_owned()),
                ..SessionSettings::default()
            })
        );
    }
    // A mode the engine calls elevated goes at the first press.
    let mut switches = loaded_with_modes(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("acceptEdits".to_owned()));
    assert!(switches.pick().is_some());
}

#[test]
fn a_dangerous_mode_marks_the_header_for_any_agent() {
    let mut claude = row(AgentKind::Claude);
    claude.permission_mode = Some("bypassPermissions".to_owned());
    assert!(loaded_with_modes(claude).full_access());
    assert!(loaded_with_modes(codex_row(Some("yolo"))).full_access());
    assert!(!loaded_with_modes(row(AgentKind::Claude)).full_access());
    assert!(!loaded_with_modes(codex_row(None)).full_access());
}

#[test]
fn only_a_custom_codex_sandbox_failure_shows_the_private_profile_notice() {
    let mut row = codex_row(None);
    row.state = SessionState::Failed;
    row.failure = Some(FailureCode::CodexSandboxNotReady);
    let subscription = loaded(row.clone()).notes();
    assert!(subscription.sandbox_not_ready);
    assert!(!subscription.responses_sandbox_not_ready);
    row.provider = Some(navak_core::provider::ProviderId::parse("p-office").unwrap());
    assert!(loaded(row.clone()).notes().responses_sandbox_not_ready);
    row.failure = None;
    row.last_error = Some("Codex's Windows sandbox is not set up (status notConfigured)".into());
    assert!(loaded(row.clone()).notes().responses_sandbox_not_ready);
    row.failure = Some(FailureCode::AgentNotFound);
    assert!(!loaded(row).notes().responses_sandbox_not_ready);
}

#[test]
fn the_failure_code_decides_the_sandbox_hint_over_the_words() {
    let failed = |failure: Option<FailureCode>, words: &str| {
        let mut session = codex_row(None);
        session.state = SessionState::Failed;
        session.failure = failure;
        session.last_error = Some(words.to_owned());
        loaded(session).sandbox_not_ready()
    };
    // The code says so, whatever the words.
    assert!(failed(
        Some(FailureCode::CodexSandboxNotReady),
        "sandbox trouble in other words"
    ));
    // Another code: not the sandbox, even with its words.
    let words = "Codex's Windows sandbox is not set up (status notConfigured); run `codex` once";
    assert!(!failed(Some(FailureCode::AgentNotFound), words));
    assert!(!failed(Some(FailureCode::Other), words));
    // No code (an engine older than 1.15): the words decide.
    assert!(failed(None, words));
}

#[test]
fn full_access_that_may_still_be_in_force_keeps_the_mark() {
    let mut switches = loaded(codex_row(Some("read-only")));
    let live = LiveSettings {
        settings: SessionSettings {
            permission_mode: Some("full-access".to_owned()),
            ..SessionSettings::default()
        },
        unconfirmed: vec![navak_ipc::SettingName::PermissionMode],
    };
    switches.on_session_updated(&codex_row(Some("read-only")), Some(&live));
    // The looser of the two Codex presets shows, and the header marks it.
    assert_eq!(
        switches.label(Switch::Mode).value,
        LabelValue::Mode("full-access".to_owned())
    );
    assert!(switches.full_access());
}

#[test]
fn a_codex_failure_for_its_sandbox_is_read_and_told_apart() {
    let mut switches = loaded(codex_row(None));
    assert!(!switches.sandbox_not_ready());
    // The state comes first; the reason is in the row, read again.
    let read = switches
        .on_state(&id(), SessionState::Failed)
        .expect("the row is read again");
    assert_eq!(read.op, SwitchOp::Read);
    assert_eq!(switches.on_state(&id(), SessionState::Failed), None);
    let mut failed = codex_row(None);
    failed.state = SessionState::Failed;
    failed.last_error = Some(
        "Codex's Windows sandbox is not set up (status notConfigured); run `codex` once".to_owned(),
    );
    let snapshot = SwitchSnapshot {
        providers: None,
        session: failed.clone(),
        live_settings: None,
        agents: agents(),
        profiles: None,
        modes: Vec::new(),
        outbox_unguarded: false,
    };
    switches.on_answer(read.request, Ok(SwitchReply::Read(Box::new(snapshot))));
    assert!(switches.sandbox_not_ready());
    // Started again: the hint goes.
    switches.on_state(&id(), SessionState::Waking);
    assert!(!switches.sandbox_not_ready());
    // Another failure is not the sandbox's.
    failed.last_error = Some("the agent process exited with code 1".to_owned());
    switches.on_session_updated(&failed, None);
    assert!(!switches.sandbox_not_ready());
    // Nor is a Claude session's, whatever its words.
    let mut claude = row(AgentKind::Claude);
    claude.state = SessionState::Failed;
    claude.last_error = Some("sandbox is not set up".to_owned());
    assert!(!loaded(claude).sandbox_not_ready());
}

#[test]
fn codex_models_are_asked_for_codex() {
    let mut switches = loaded(codex_row(None));
    let ask = switches.open(Switch::Model).expect("asked");
    assert_eq!(ask.op, SwitchOp::Models(AgentKind::Codex));
}

#[test]
fn the_agent_is_chosen_only_before_the_first_message() {
    let mut switches = loaded(row(AgentKind::Claude));
    assert!(!switches.label(Switch::Agent).locked);
    assert_eq!(switches.open(Switch::Agent), None);
    let menu = switches.menu().expect("open before the first message");
    let codex = menu
        .rows()
        .iter()
        .find(|row| row.kind == RowKind::Agent(AgentKind::Codex))
        .expect("codex");
    // The engine runs Codex sessions, but cannot move one to it.
    assert_eq!(codex.blocked, Some(Blocked::AgentChangeUnsupported));
    switches.message_sent(&id());
    assert!(switches.menu().is_none());
    assert!(switches.label(Switch::Agent).locked);
    switches.open(Switch::Agent);
    assert!(switches.menu().is_none());
}

#[test]
fn a_session_with_a_turn_behind_it_has_its_agent_fixed() {
    let mut session = row(AgentKind::Claude);
    session.agent_session_id = Some("agent".to_owned());
    let switches = loaded(session);
    assert!(switches.started());
    assert!(switches.label(Switch::Agent).locked);
}

#[test]
fn a_model_change_after_the_first_message_warns_of_its_cost() {
    let mut switches = loaded(row(AgentKind::Claude));
    with_models(&mut switches);
    assert!(!switches.menu().expect("open").cost_warning());
    switches.message_sent(&id());
    switches.close();
    switches.open(Switch::Model);
    assert!(switches.menu().expect("open").cost_warning());
}

#[test]
fn a_mode_the_engine_reports_without_a_change_here_is_said() {
    let mut switches = loaded(row(AgentKind::Claude));
    // The agent left `auto` after a model change that does not take it.
    let mut updated = row(AgentKind::Claude);
    updated.permission_mode = Some("default".to_owned());
    switches.on_session_updated(&updated, None);
    let label = switches.label(Switch::Mode);
    assert_eq!(label.value, LabelValue::Mode("default".to_owned()));
    assert_eq!(label.note, Some(Note::ModeChanged("default".to_owned())));
}

#[test]
fn the_users_own_mode_change_is_not_reported_as_one_from_outside() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("plan".to_owned()));
    let change = switches.pick().expect("a change");
    let mut after = row(AgentKind::Claude);
    after.permission_mode = Some("plan".to_owned());
    // The event may come before the answer, or after it.
    switches.on_session_updated(&after, None);
    assert_eq!(switches.label(Switch::Mode).note, None);
    switches.on_answer(
        change.request,
        configured(
            after.clone(),
            SettingsApplied {
                permission_mode: Some(SettingApplied::Now),
                ..SettingsApplied::default()
            },
        ),
    );
    switches.on_session_updated(&after, None);
    assert_eq!(switches.label(Switch::Mode).note, None);
}

#[test]
fn another_sessions_events_and_late_answers_change_nothing() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("plan".to_owned()));
    let change = switches.pick().expect("a change");
    let mut other = row(AgentKind::Claude);
    other.id = SessionId("s2".to_owned());
    other.permission_mode = Some("plan".to_owned());
    switches.on_session_updated(&other, None);
    assert_eq!(switches.mode(), "auto");
    // The user moves to another session before the answer.
    let read = switches.set_session(Some(SessionId("s2".to_owned())), Some(AgentKind::Claude));
    assert!(read.is_some());
    switches.on_answer(change.request, Err(ActionError::Unavailable));
    assert_eq!(switches.label(Switch::Mode).note, None);
    assert!(switches.pending().is_none());
}

#[test]
fn reading_the_same_session_again_sends_nothing() {
    let mut switches = loaded(row(AgentKind::Claude));
    assert_eq!(
        switches.set_session(Some(id()), Some(AgentKind::Claude)),
        None
    );
    assert!(switches.reread().is_some());
    assert_eq!(switches.set_session(None, None), None);
    assert!(switches.reread().is_none());
}

#[test]
fn a_failed_model_list_says_so_and_is_asked_for_again() {
    let mut switches = loaded(row(AgentKind::Claude));
    let ask = switches.open(Switch::Model).expect("asked");
    switches.on_answer(ask.request, Err(ActionError::Unavailable));
    assert_eq!(switches.menu().map(Menu::status), Some(MenuStatus::Failed));
    switches.close();
    assert!(switches.open(Switch::Model).is_some());
}

#[test]
fn the_effort_key_before_the_list_comes_still_lands_on_the_effort() {
    let (mut switches, _) = account_menu(SessionState::Asleep);
    let ask = switches.open_effort().expect("the models are asked for");
    switches.on_answer(ask.request, Ok(SwitchReply::Models(Box::new(models()))));
    let menu = switches.menu().expect("open");
    let selected = menu.selected().expect("selected");
    assert_eq!(
        menu.rows()[selected].kind,
        RowKind::Effort("high".to_owned())
    );
}

#[test]
fn a_model_change_that_moves_the_agent_out_of_its_mode_is_said_at_the_mode() {
    let mut switches = loaded(row(AgentKind::Claude));
    with_models(&mut switches);
    select(
        &mut switches,
        &RowKind::Model {
            value: "haiku".to_owned(),
            name: "Haiku".to_owned(),
        },
    );
    let change = switches.pick().expect("a change");
    // The answer comes first and already carries the new mode.
    let mut after = row(AgentKind::Claude);
    after.model = Some("haiku".to_owned());
    after.permission_mode = Some("default".to_owned());
    switches.on_answer(
        change.request,
        configured(
            after.clone(),
            SettingsApplied {
                model: Some(SettingApplied::Now),
                ..SettingsApplied::default()
            },
        ),
    );
    switches.on_session_updated(&after, None);
    assert_eq!(
        switches.label(Switch::Mode).note,
        Some(Note::ModeChanged("default".to_owned()))
    );
    assert_eq!(switches.label(Switch::Model).note, None);
}

#[test]
fn a_held_key_cannot_confirm_running_without_permission_prompts() {
    let mut switches = loaded(row(AgentKind::Claude));
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode(DANGEROUS_MODE.to_owned()));
    assert_eq!(switches.pick_from(false), None, "the first press only arms");
    // The same key, still down, repeats.
    assert_eq!(
        switches.pick_from(true),
        None,
        "a repeat of the arming key confirmed the dangerous mode"
    );
    assert!(switches.pending().is_none());
    // A fresh press does.
    assert!(switches.pick_from(false).is_some());
}

#[test]
fn a_mode_stored_for_the_next_start_keeps_saying_so_after_coming_back() {
    let mut busy = row(AgentKind::Claude);
    busy.state = SessionState::Active;
    let mut switches = loaded(busy.clone());
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("plan".to_owned()));
    let change = switches.pick().expect("a change");
    let mut stored = busy;
    stored.permission_mode = Some("plan".to_owned());
    switches.on_answer(
        change.request,
        configured(
            stored.clone(),
            SettingsApplied {
                permission_mode: Some(SettingApplied::NextStart),
                ..SettingsApplied::default()
            },
        ),
    );
    assert_eq!(switches.label(Switch::Mode).note, Some(Note::NextStart));
    // Away to another session and back before the turn ends.
    switches.set_session(Some(SessionId("s2".to_owned())), Some(AgentKind::Claude));
    let read = switches
        .set_session(Some(id()), Some(AgentKind::Claude))
        .expect("a read");
    let snapshot = SwitchSnapshot {
        providers: None,
        session: stored,
        live_settings: None,
        agents: agents(),
        profiles: Some(profiles()),
        modes: Vec::new(),
        outbox_unguarded: false,
    };
    switches.on_answer(read.request, Ok(SwitchReply::Read(Box::new(snapshot))));
    let note = switches.label(Switch::Mode).note;
    assert!(
        matches!(note, Some(Note::NextStart | Note::Unknown)),
        "the stored mode reads as in effect while the live process may run the old one: {note:?}"
    );
}

#[test]
fn a_mode_stored_for_the_next_start_is_plain_once_the_process_is_gone() {
    let mut busy = row(AgentKind::Claude);
    busy.state = SessionState::Active;
    let mut switches = loaded(busy.clone());
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("plan".to_owned()));
    let change = switches.pick().expect("a change");
    let mut stored = busy;
    stored.permission_mode = Some("plan".to_owned());
    switches.on_answer(
        change.request,
        configured(
            stored.clone(),
            SettingsApplied {
                permission_mode: Some(SettingApplied::NextStart),
                ..SettingsApplied::default()
            },
        ),
    );
    switches.set_session(Some(SessionId("s2".to_owned())), Some(AgentKind::Claude));
    let read = switches
        .set_session(Some(id()), Some(AgentKind::Claude))
        .expect("a read");
    stored.state = SessionState::Asleep;
    let snapshot = SwitchSnapshot {
        providers: None,
        session: stored,
        live_settings: None,
        agents: agents(),
        profiles: Some(profiles()),
        modes: Vec::new(),
        outbox_unguarded: false,
    };
    switches.on_answer(read.request, Ok(SwitchReply::Read(Box::new(snapshot))));
    // No process: the next start is the only one, and it takes the mode.
    assert_eq!(switches.label(Switch::Mode).note, Some(Note::NextStart));
}

/// What a live process runs with: `mode`, and whether its change is
/// unconfirmed.
fn live(mode: &str, unsure: bool) -> LiveSettings {
    LiveSettings {
        settings: SessionSettings {
            permission_mode: Some(mode.to_owned()),
            ..SessionSettings::default()
        },
        unconfirmed: if unsure {
            vec![navak_ipc::SettingName::PermissionMode]
        } else {
            Vec::new()
        },
    }
}

/// A fresh switch read of a row stored in `stored` whose process runs `live`.
fn read_with_live(stored: &str, live: Option<LiveSettings>) -> Switches {
    let mut session = row(AgentKind::Claude);
    session.state = SessionState::Active;
    session.permission_mode = Some(stored.to_owned());
    let mut switches = Switches::new();
    let read = switches
        .set_session(Some(id()), Some(AgentKind::Claude))
        .expect("a read");
    let snapshot = SwitchSnapshot {
        providers: None,
        session,
        live_settings: live,
        agents: agents(),
        profiles: Some(profiles()),
        modes: Vec::new(),
        outbox_unguarded: false,
    };
    switches.on_answer(read.request, Ok(SwitchReply::Read(Box::new(snapshot))));
    switches
}

#[test]
fn a_fresh_read_shows_the_mode_the_live_process_runs_and_the_stored_one_beside() {
    let switches = read_with_live("plan", Some(live("bypassPermissions", false)));
    let label = switches.label(Switch::Mode);
    assert_eq!(
        label.value,
        LabelValue::Mode("bypassPermissions".to_owned()),
        "the stricter stored mode is shown while the process runs without prompts"
    );
    assert_eq!(
        label.mode_gap,
        Some(ModeGap {
            stored: "plan".to_owned(),
            unsure: false,
        })
    );
}

#[test]
fn an_update_from_elsewhere_shows_the_mode_in_force_and_the_one_waiting() {
    let mut switches = read_with_live("auto", Some(live("auto", false)));
    assert_eq!(switches.label(Switch::Mode).mode_gap, None);
    let mut stored = row(AgentKind::Claude);
    stored.state = SessionState::Active;
    stored.permission_mode = Some("plan".to_owned());
    switches.on_session_updated(&stored, Some(&live("auto", false)));
    let label = switches.label(Switch::Mode);
    assert_eq!(
        label.value,
        LabelValue::Mode("auto".to_owned()),
        "the stricter stored mode is shown while the process runs the looser one"
    );
    assert_eq!(
        label.mode_gap,
        Some(ModeGap {
            stored: "plan".to_owned(),
            unsure: false,
        })
    );
}

#[test]
fn an_unconfirmed_mode_shows_the_looser_of_the_two_as_maybe() {
    // The engine reports the loosest mode that may be in force.
    let switches = read_with_live("plan", Some(live("acceptEdits", true)));
    let label = switches.label(Switch::Mode);
    assert_eq!(label.value, LabelValue::Mode("acceptEdits".to_owned()));
    assert_eq!(
        label.mode_gap,
        Some(ModeGap {
            stored: "plan".to_owned(),
            unsure: true,
        })
    );
    // Even if the live value is the stricter one, the looser shows.
    let switches = read_with_live("bypassPermissions", Some(live("default", true)));
    let label = switches.label(Switch::Mode);
    assert_eq!(
        label.value,
        LabelValue::Mode("bypassPermissions".to_owned()),
        "a stricter mode than may be in force is shown"
    );
    assert_eq!(
        label.mode_gap,
        Some(ModeGap {
            stored: "bypassPermissions".to_owned(),
            unsure: true,
        })
    );
}

#[test]
fn an_engine_without_live_settings_shows_the_stored_mode_as_before() {
    let switches = read_with_live("plan", None);
    let label = switches.label(Switch::Mode);
    assert_eq!(label.value, LabelValue::Mode("plan".to_owned()));
    assert_eq!(label.mode_gap, None);
}

#[test]
fn a_mode_waiting_for_the_next_start_survives_leaving_during_its_read() {
    let mut busy = row(AgentKind::Claude);
    busy.state = SessionState::Active;
    let mut switches = loaded(busy.clone());
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("plan".to_owned()));
    let change = switches.pick().expect("a change");
    let mut stored = busy;
    stored.permission_mode = Some("plan".to_owned());
    switches.on_answer(
        change.request,
        configured(
            stored.clone(),
            SettingsApplied {
                permission_mode: Some(SettingApplied::NextStart),
                ..SettingsApplied::default()
            },
        ),
    );
    // Away and back; away again before the read of the session comes.
    switches.set_session(Some(SessionId("s2".to_owned())), Some(AgentKind::Claude));
    let unanswered = switches
        .set_session(Some(id()), Some(AgentKind::Claude))
        .expect("a read");
    switches.set_session(Some(SessionId("s3".to_owned())), Some(AgentKind::Claude));
    // The late answer of the abandoned read changes nothing.
    let late = SwitchSnapshot {
        providers: None,
        session: stored.clone(),
        live_settings: None,
        agents: agents(),
        profiles: Some(profiles()),
        modes: Vec::new(),
        outbox_unguarded: false,
    };
    switches.on_answer(unanswered.request, Ok(SwitchReply::Read(Box::new(late))));
    let read = switches
        .set_session(Some(id()), Some(AgentKind::Claude))
        .expect("a read");
    let snapshot = SwitchSnapshot {
        providers: None,
        session: stored,
        live_settings: None,
        agents: agents(),
        profiles: Some(profiles()),
        modes: Vec::new(),
        outbox_unguarded: false,
    };
    switches.on_answer(read.request, Ok(SwitchReply::Read(Box::new(snapshot))));
    let note = switches.label(Switch::Mode).note;
    assert!(
        matches!(note, Some(Note::NextStart | Note::Unknown)),
        "the warning was lost while its read was under way: {note:?}"
    );
}

/// The Codex mode menu open on `full-access`, armed by one press at `at`.
fn armed_full_access(at: std::time::Instant) -> Switches {
    let mut switches = loaded(codex_row(Some("auto")));
    switches.open(Switch::Mode);
    select(
        &mut switches,
        &RowKind::Mode(CODEX_DANGEROUS_MODE.to_owned()),
    );
    assert_eq!(switches.pick_at(false, at), None, "one press only arms it");
    assert!(switches.menu().and_then(Menu::armed).is_some());
    switches
}

#[test]
fn full_access_armed_before_focus_left_the_menu_needs_two_fresh_presses() {
    let now = std::time::Instant::now();
    let mut switches = armed_full_access(now);
    // The palette took focus, then gave it back to the open menu.
    switches.focus_left();
    assert_eq!(
        switches.pick_at(false, now),
        None,
        "a press after focus came back confirmed the arming from before"
    );
    let change = switches
        .pick_at(false, now)
        .expect("two fresh presses still confirm");
    assert_eq!(
        change.op,
        SwitchOp::Configure(SessionSettings {
            permission_mode: Some(CODEX_DANGEROUS_MODE.to_owned()),
            ..SessionSettings::default()
        })
    );
}

#[test]
fn full_access_armed_long_ago_needs_two_fresh_presses() {
    let then = std::time::Instant::now();
    let mut switches = armed_full_access(then);
    let later = then + ARM_TIMEOUT + std::time::Duration::from_millis(1);
    assert_eq!(
        switches.pick_at(false, later),
        None,
        "a press long after the arming confirmed it"
    );
    assert!(switches.pick_at(false, later).is_some());
    // Within the time the second press confirms.
    let mut quick = armed_full_access(then);
    assert!(
        quick
            .pick_at(
                false,
                then + ARM_TIMEOUT - std::time::Duration::from_millis(1)
            )
            .is_some()
    );
}

#[test]
fn full_access_arming_goes_with_the_menu_and_the_session() {
    let now = std::time::Instant::now();
    let mut switches = armed_full_access(now);
    switches.close();
    switches.open(Switch::Mode);
    select(
        &mut switches,
        &RowKind::Mode(CODEX_DANGEROUS_MODE.to_owned()),
    );
    assert_eq!(switches.menu().and_then(Menu::armed), None);
    assert_eq!(
        switches.pick_at(false, now),
        None,
        "closing kept the arming"
    );
    // Another session and back: nothing armed is carried.
    let mut switches = armed_full_access(now);
    switches.set_session(Some(SessionId("s2".to_owned())), Some(AgentKind::Codex));
    switches.set_session(Some(id()), Some(AgentKind::Codex));
    assert!(switches.menu().is_none());
}

#[test]
fn a_codex_session_whose_settings_are_not_read_yet_is_marked_unknown() {
    let mut switches = Switches::new();
    let read = switches
        .set_session(Some(id()), Some(AgentKind::Codex))
        .expect("a read");
    assert!(!switches.full_access());
    assert!(
        switches.access_unknown(),
        "a Codex session showed no mark while its settings were read"
    );
    assert!(switches.notes().access_unknown);
    // The read failed: still unknown, not «sandboxed».
    switches.on_answer(read.request, Err(ActionError::Unavailable));
    assert!(switches.access_unknown(), "a failed read cleared the mark");
    // Read again, with the preset known: the mark is the real one.
    let read = switches.reread().expect("a read");
    let snapshot = SwitchSnapshot {
        providers: None,
        session: codex_row(Some("full-access")),
        live_settings: None,
        agents: agents(),
        profiles: None,
        modes: Vec::new(),
        outbox_unguarded: false,
    };
    switches.on_answer(read.request, Ok(SwitchReply::Read(Box::new(snapshot))));
    assert!(!switches.access_unknown());
    assert!(switches.full_access());
    // A Claude session is never marked so.
    let mut claude = Switches::new();
    claude.set_session(Some(id()), Some(AgentKind::Claude));
    assert!(!claude.access_unknown());
}

#[test]
fn only_the_engine_s_own_sandbox_failure_shows_the_hint() {
    let mut failed = codex_row(None);
    failed.state = SessionState::Failed;
    // Another failure that quotes the same words is not the sandbox's.
    failed.last_error = Some(
        "could not prepare the MCP servers: x: Codex's Windows sandbox is not set up".to_owned(),
    );
    assert!(
        !loaded(failed.clone()).sandbox_not_ready(),
        "words inside another failure showed the sandbox hint"
    );
    failed.last_error = Some("the agent said: sandbox is not set up".to_owned());
    assert!(!loaded(failed.clone()).sandbox_not_ready());
    failed.last_error = Some(
        "Codex's Windows sandbox is not set up (status notConfigured); run `codex` once".to_owned(),
    );
    assert!(loaded(failed).sandbox_not_ready());
}

/// Switches of `session` read with `outbox_unguarded` as the engine says.
fn loaded_unguarded(session: Session, unguarded: bool) -> Switches {
    let mut switches = Switches::new();
    let read = switches
        .set_session(Some(session.id.clone()), Some(session.agent))
        .expect("a read");
    let snapshot = SwitchSnapshot {
        providers: None,
        session,
        live_settings: None,
        agents: agents(),
        profiles: Some(profiles()),
        modes: Vec::new(),
        outbox_unguarded: unguarded,
    };
    switches.on_answer(read.request, Ok(SwitchReply::Read(Box::new(snapshot))));
    switches
}

#[test]
fn an_unguarded_session_is_marked_on_the_mode_switch_only() {
    let switches = loaded_unguarded(row(AgentKind::Codex), true);
    assert!(switches.outbox_unguarded());
    assert!(switches.label(Switch::Mode).unguarded);
    for other in [Switch::Agent, Switch::Model, Switch::Mcp] {
        assert!(!switches.label(other).unguarded, "{other:?}");
    }
    let guarded = loaded_unguarded(row(AgentKind::Codex), false);
    assert!(!guarded.label(Switch::Mode).unguarded);
}

#[test]
fn the_runtime_event_of_a_1_28_engine_moves_the_outbox_mark() {
    let mut switches = loaded_unguarded(row(AgentKind::Codex), false);
    // Another session's runtime says nothing of this one.
    let other = SessionId("other".to_owned());
    assert!(!switches.on_runtime(&other, true, true));
    assert!(!switches.label(Switch::Mode).unguarded);
    // The engine dropped the hold without a new process or a mode change.
    assert!(switches.on_runtime(&id(), true, true));
    assert!(switches.label(Switch::Mode).unguarded);
    assert!(!switches.on_runtime(&id(), true, true), "no change");
    assert!(switches.on_runtime(&id(), false, true));
    assert!(!switches.outbox_unguarded());
}

#[test]
fn an_older_engines_runtime_event_leaves_the_outbox_mark_as_read() {
    // An engine before 1.28 leaves the field out, which reads as "guarded".
    let mut switches = loaded_unguarded(row(AgentKind::Codex), true);
    assert!(!switches.on_runtime(&id(), false, false));
    assert!(switches.outbox_unguarded());
}

#[test]
fn a_new_process_asks_again_whether_the_outbox_guards_it() {
    let mut switches = loaded_unguarded(row(AgentKind::Codex), false);
    // Idle has a process already: nothing new started.
    assert_eq!(switches.on_state(&id(), SessionState::Active), None);
    assert_eq!(switches.on_state(&id(), SessionState::Asleep), None);
    let ask = switches
        .on_state(&id(), SessionState::Waking)
        .expect("the runtime is asked on a new process");
    assert_eq!(ask.op, SwitchOp::Runtime);
    // One read at a time.
    switches.on_state(&id(), SessionState::Asleep);
    assert_eq!(switches.on_state(&id(), SessionState::Waking), None);
    assert_eq!(
        switches.on_answer(
            ask.request,
            Ok(SwitchReply::Runtime {
                outbox_unguarded: true
            })
        ),
        None
    );
    assert!(switches.label(Switch::Mode).unguarded);
    // A failed read leaves what was known.
    switches.on_state(&id(), SessionState::Asleep);
    let again = switches
        .on_state(&id(), SessionState::Waking)
        .expect("asked again");
    switches.on_answer(again.request, Err(ActionError::Unavailable));
    assert!(switches.label(Switch::Mode).unguarded);
}

#[test]
fn a_mode_change_asks_again_whether_the_outbox_guards_the_session() {
    let mut switches = loaded_unguarded(row(AgentKind::Codex), true);
    switches.open(Switch::Mode);
    select(&mut switches, &RowKind::Mode("read-only".to_owned()));
    let change = switches.pick().expect("a change");
    let mut after = row(AgentKind::Codex);
    after.permission_mode = Some("read-only".to_owned());
    let ask = switches
        .on_answer(
            change.request,
            configured(
                after,
                SettingsApplied {
                    permission_mode: Some(SettingApplied::Now),
                    ..SettingsApplied::default()
                },
            ),
        )
        .expect("the runtime is asked after a mode change");
    assert_eq!(ask.op, SwitchOp::Runtime);
    switches.on_answer(
        ask.request,
        Ok(SwitchReply::Runtime {
            outbox_unguarded: false,
        }),
    );
    assert!(!switches.label(Switch::Mode).unguarded);
}

#[test]
fn another_session_starts_with_no_mark_until_its_runtime_is_read() {
    let mut switches = loaded_unguarded(row(AgentKind::Codex), true);
    let mut other = row(AgentKind::Codex);
    other.id = SessionId("s2".to_owned());
    switches.set_session(Some(other.id), Some(AgentKind::Codex));
    assert!(!switches.label(Switch::Mode).unguarded);
}

#[test]
fn the_provider_mark_shows_a_custom_provider_only() {
    use navak_core::provider::ProviderId;
    let custom = ProviderId::parse("p-relay").expect("a provider id");
    assert_eq!(provider_label(Some(&custom)).as_deref(), Some("relay"));
    let own = ProviderId::builtin(AgentKind::Claude);
    assert_eq!(provider_label(Some(&own)), None);
    assert_eq!(provider_label(None), None);
}
