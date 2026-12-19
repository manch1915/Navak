//! The three screens' models, without a window.

use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{
    InstructionsFile, InstructionsPlace, InstructionsView, InstructionsWritten, NoteCaptured,
    NoteList, NoteSummary, NoteView, SkillCatalog, SkillCatalogEntry, SkillInfo, SkillList,
    SkillPreview, SkillScope, SkillSource,
};

use super::instructions::{InstructionsModel, Notice};
use super::memory::{Face as MemoryFace, MemoryModel};
use super::skills::{Face, SkillsModel};
use super::{Refusal, owns};
use crate::engine::{PanelOp, PanelReply, PanelRequest};

fn one(asks: impl IntoIterator<Item = PanelRequest>) -> PanelRequest {
    let mut asks: Vec<_> = asks.into_iter().collect();
    assert_eq!(asks.len(), 1, "{asks:?}");
    asks.remove(0)
}

fn skill(name: &str, state: &str, source: SkillSource) -> SkillInfo {
    SkillInfo {
        agent: AgentKind::Claude,
        source,
        project_dir: None,
        plugin: None,
        dir: format!(r"C:\s\{name}"),
        skill_md: format!(r"C:\s\{name}\SKILL.md"),
        name: name.to_owned(),
        description: format!("does {name}"),
        state: state.to_owned(),
        toggleable: true,
        is_link: false,
        shadowed_by: None,
        listing_chars: 0,
        body_chars: 0,
        notes: Vec::new(),
    }
}

#[test]
fn skills_switch_filter_and_install_only_after_the_content_was_shown_and_accepted() {
    let mut model = SkillsModel::new();
    let list = one(model.open(Some(r"C:\work".to_owned())));
    assert!(owns(list.request));
    assert_eq!(list.op, PanelOp::SkillsList(Some(r"C:\work".to_owned())));
    model.on_answer(
        list.request,
        Ok(PanelReply::Skills(Box::new(SkillList {
            skills: vec![
                skill("pdf", "on", SkillSource::User),
                skill("lint", "off", SkillSource::Project),
            ],
            problems: Vec::new(),
        }))),
    );
    // The filter narrows the list; the project skill is switched in the project.
    model.set_text("LINT");
    assert_eq!(model.rows().len(), 1);
    let switch = model.toggle().unwrap();
    let PanelOp::SkillsSetState(set) = &switch.op else {
        panic!("{switch:?}");
    };
    assert_eq!(
        (set.state.as_str(), set.scope),
        ("on", Some(SkillScope::Project))
    );
    // A change lists again.
    let again = one(model.on_answer(switch.request, Ok(PanelReply::Done)));
    assert!(matches!(again.op, PanelOp::SkillsList(_)));
    model.on_answer(again.request, Ok(PanelReply::Skills(Box::default())));

    // The catalog: search, then the preview before anything is installed.
    model.switch_face();
    assert_eq!(model.face(), Face::Catalog);
    model.set_text("pdf tools");
    let search = model.enter().unwrap();
    assert_eq!(search.op, PanelOp::SkillsSearch("pdf tools".to_owned()));
    model.on_answer(
        search.request,
        Ok(PanelReply::SkillCatalog(Box::new(SkillCatalog {
            entries: vec![SkillCatalogEntry {
                id: "o/r/pdf".to_owned(),
                repo: "o/r".to_owned(),
                skill: "pdf".to_owned(),
                name: "pdf".to_owned(),
                installs: 10,
            }],
        }))),
    );
    assert!(model.install().is_none(), "nothing shown yet");
    let preview = model.enter().unwrap();
    assert!(matches!(preview.op, PanelOp::SkillsPreview(_)));
    model.on_answer(
        preview.request,
        Ok(PanelReply::SkillPreview(Box::new(SkillPreview {
            preview_id: "p1".to_owned(),
            repo: "o/r".to_owned(),
            path: "pdf".to_owned(),
            commit: "abc".to_owned(),
            name: "pdf".to_owned(),
            description: String::new(),
            hash: "h1".to_owned(),
            files: Vec::new(),
            findings: Vec::new(),
            findings_suppressed: 0,
            max_risk: None,
            notes: Vec::new(),
            needs_risk_consent: true,
            replaces: Vec::new(),
            expires_in_secs: 600,
        }))),
    );
    // A risky preview waits for the owner's consent.
    assert!(model.install().is_none());
    model.accept_risks();
    let install = model.install().unwrap();
    let PanelOp::SkillsInstall(install) = install.op else {
        panic!();
    };
    assert_eq!(
        (install.hash.as_str(), install.accept_risks, install.scope),
        ("h1", true, SkillScope::User)
    );
}

#[test]
fn memory_lists_searches_reads_and_saves_a_quick_note_of_the_session() {
    let session = SessionId("s1".to_owned());
    let mut model = MemoryModel::new();
    let list = one(model.open(Some(session.clone())));
    model.on_answer(
        list.request,
        Ok(PanelReply::Notes(Box::new(NoteList {
            root: r"C:\notes".to_owned(),
            notes: vec![NoteSummary {
                path: "infra/Caddy.md".to_owned(),
                title: "Caddy".to_owned(),
                note_type: None,
                tags: Vec::new(),
                modified: None,
            }],
            total: 1,
            skipped: 0,
            limited: false,
        }))),
    );
    let rows = model.rows().unwrap();
    assert_eq!(
        (rows[0].title.as_str(), rows[0].detail.as_str()),
        ("Caddy", "infra")
    );
    // The same (empty) query opens the note; a new one searches.
    let read = model.enter().unwrap();
    assert_eq!(read.op, PanelOp::NotesRead("infra/Caddy.md".to_owned()));
    model.on_answer(
        read.request,
        Ok(PanelReply::Note(Box::new(NoteView {
            path: "infra/Caddy.md".to_owned(),
            title: "Caddy".to_owned(),
            note_type: None,
            tags: Vec::new(),
            text: "# Caddy".to_owned(),
            fingerprint: "f".repeat(64),
            observations: Vec::new(),
            relations: Vec::new(),
            modified: None,
        }))),
    );
    assert_eq!(model.face(), MemoryFace::Note);
    assert!(model.back());
    model.set_query("caddy");
    assert!(matches!(model.enter().unwrap().op, PanelOp::NotesSearch(_)));

    // A refusal (no notes folder) is told with the engine's words.
    let mut off = MemoryModel::new();
    let list = one(off.open(None));
    off.on_answer(
        list.request,
        Ok(PanelReply::KnowledgeRefused(Refusal::Unavailable(
            "notes folder is not set".to_owned(),
        ))),
    );
    assert!(off.problem().is_some());

    // A quick note carries the session and lists again once saved.
    let mut model = MemoryModel::new();
    let list = one(model.open(Some(session.clone())));
    model.on_answer(list.request, Ok(PanelReply::Notes(Box::default())));
    assert!(
        model.capture("x").is_none(),
        "only from the quick note's face"
    );
    model.start_capture();
    let capture = model.capture("  Use the staging pipe  ").unwrap();
    let PanelOp::NotesCapture(note) = &capture.op else {
        panic!();
    };
    assert_eq!(
        (note.text.as_str(), note.session_id.as_ref()),
        ("Use the staging pipe", Some(&session))
    );
    let after = model.on_answer(
        capture.request,
        Ok(PanelReply::NoteCaptured(Box::new(NoteCaptured {
            path: "Use the staging pipe.md".to_owned(),
            title: "Use the staging pipe".to_owned(),
            text: String::new(),
            written: true,
        }))),
    );
    assert_eq!(after.len(), 1);
    assert_eq!(model.saved(), Some("Use the staging pipe.md"));
    assert_eq!(model.face(), MemoryFace::List);
}

#[test]
fn instructions_save_against_the_fingerprint_read_and_never_drop_a_draft_silently() {
    let session = SessionId("s1".to_owned());
    let mut model = InstructionsModel::new();
    let read = one(model.open(Some(session.clone())));
    let PanelOp::InstructionsRead(asked) = &read.op else {
        panic!();
    };
    assert_eq!(asked.file, InstructionsFile::ClaudeMd);
    assert_eq!(
        asked.place,
        InstructionsPlace::Project {
            session_id: session
        }
    );
    model.on_answer(
        read.request,
        Ok(PanelReply::Instructions(Box::new(InstructionsView {
            path: r"C:\work\CLAUDE.md".to_owned(),
            exists: true,
            text: "# Old".to_owned(),
            fingerprint: "a".repeat(64),
        }))),
    );
    assert_eq!(model.take_fresh().as_deref(), Some("# Old"));
    assert!(model.save().is_none(), "nothing changed");
    model.set_draft("# New");
    assert!(model.dirty());

    // A switch with unsaved text only warns; the draft stays.
    assert!(model.switch_file().is_none());
    assert_eq!(model.notice(), Some(&Notice::Unsaved));
    assert_eq!(model.draft(), "# New");

    let save = model.save().unwrap();
    let PanelOp::InstructionsWrite(write) = &save.op else {
        panic!();
    };
    assert_eq!(
        (write.text.as_str(), write.base.as_str()),
        ("# New", "a".repeat(64).as_str())
    );
    model.on_answer(
        save.request,
        Ok(PanelReply::InstructionsWritten(Box::new(
            InstructionsWritten {
                path: r"C:\work\CLAUDE.md".to_owned(),
                fingerprint: "b".repeat(64),
                backup: Some(r"C:\work\CLAUDE.md.bak".to_owned()),
            },
        ))),
    );
    assert!(!model.dirty());
    assert!(matches!(model.notice(), Some(Notice::Saved(Some(_)))));

    // A file changed on disk keeps the draft and says so.
    model.set_draft("# Newer");
    let save = model.save().unwrap();
    model.on_answer(
        save.request,
        Ok(PanelReply::KnowledgeRefused(Refusal::Changed)),
    );
    assert!(model.dirty());
    assert_eq!(model.draft(), "# Newer");

    // Without a session only the global file is offered.
    let mut lone = InstructionsModel::new();
    let read = one(lone.open(None));
    let PanelOp::InstructionsRead(asked) = &read.op else {
        panic!();
    };
    assert_eq!(asked.place, InstructionsPlace::Global);
    assert!(lone.switch_place().is_none());
}
