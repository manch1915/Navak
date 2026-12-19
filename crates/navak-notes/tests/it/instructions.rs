//! Instruction files on temporary folder trees: load order, previews, imports and saving.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use navak_notes::instructions::{
    Agent, AgentsMdMode, FileState, Load, Origin, Reason, Request, RulesFile, SourceStatus,
    Warning, WriteRoots, preview, read_file, resolve, save_file,
};
use navak_notes::{Error, Fingerprint, LineEnding, NoFilter};

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

/// `tmp/home` (with `.claude`), `tmp/work` (the top of the walk), `tmp/work/repo` (the
/// project) and `tmp/work/repo/pkg` (the working folder).
struct Tree {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    claude_home: PathBuf,
    codex_home: PathBuf,
    work: PathBuf,
    repo: PathBuf,
    cwd: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        let home = root.join("home");
        let work = root.join("work");
        let repo = work.join("repo");
        let cwd = repo.join("pkg");
        for dir in [&home, &cwd] {
            fs::create_dir_all(dir).unwrap();
        }
        Self {
            claude_home: home.join(".claude"),
            codex_home: home.join(".codex"),
            _tmp: tmp,
            root,
            home,
            work,
            repo,
            cwd,
        }
    }

    fn request(&self, agent: Agent) -> Request {
        let mut r = Request::new(agent, &self.cwd);
        r.project_root = Some(self.repo.clone());
        r.top = Some(self.work.clone());
        r.home = Some(self.home.clone());
        r.agent_home = Some(match agent {
            Agent::ClaudeCode => self.claude_home.clone(),
            Agent::Codex => self.codex_home.clone(),
        });
        r
    }
}

fn read_at_start(files: &[RulesFile]) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|f| f.state == FileState::Read && f.load == Load::Startup)
        .map(|f| f.path.clone())
        .collect()
}

fn state_of(files: &[RulesFile], path: &Path) -> Option<FileState> {
    files.iter().find(|f| f.path == path).map(|f| f.state)
}

#[test]
fn claude_code_loads_home_then_repo_then_nested_then_rules() {
    let t = Tree::new();
    write(&t.claude_home.join("CLAUDE.md"), "user");
    write(&t.claude_home.join("rules/style.md"), "style");
    write(
        &t.claude_home.join("rules/rust.md"),
        "---\npaths: [\"**/*.rs\"]\n---\nrust",
    );
    write(&t.work.join("CLAUDE.md"), "work");
    write(&t.repo.join("CLAUDE.md"), "repo");
    write(&t.repo.join("CLAUDE.local.md"), "local");
    write(&t.repo.join("AGENTS.md"), "agents");
    write(&t.repo.join(".claude/rules/a.md"), "rule a");
    write(&t.cwd.join(".claude/CLAUDE.md"), "pkg");
    write(&t.cwd.join("sub/CLAUDE.md"), "sub");
    write(&t.cwd.join("node_modules/x/CLAUDE.md"), "skipped");

    let files = resolve(&t.request(Agent::ClaudeCode));
    assert_eq!(
        read_at_start(&files),
        vec![
            t.claude_home.join("CLAUDE.md"),
            t.claude_home.join("rules/style.md"),
            t.work.join("CLAUDE.md"),
            t.repo.join("CLAUDE.md"),
            t.repo.join("CLAUDE.local.md"),
            t.cwd.join(".claude/CLAUDE.md"),
            t.repo.join(".claude/rules/a.md"),
        ]
    );
    assert_eq!(
        state_of(&files, &t.repo.join("AGENTS.md")),
        Some(FileState::ShadowedByClaudeMd)
    );
    // The working folder's own CLAUDE.md is offered for creation.
    assert_eq!(
        state_of(&files, &t.cwd.join("CLAUDE.md")),
        Some(FileState::Absent)
    );
    let later: Vec<(&Path, &Load)> = files
        .iter()
        .filter(|f| f.load != Load::Startup)
        .map(|f| (f.path.as_path(), &f.load))
        .collect();
    assert_eq!(
        later,
        vec![
            (
                t.claude_home.join("rules/rust.md").as_path(),
                &Load::WhenPathsMatch(vec!["**/*.rs".into()])
            ),
            (
                t.cwd.join("sub/CLAUDE.md").as_path(),
                &Load::WhenFolderTouched
            ),
        ]
    );
    assert!(
        files
            .iter()
            .all(|f| !f.path.starts_with(t.cwd.join("node_modules")))
    );
    // Nothing above the top of the walk is looked at.
    assert!(files.iter().all(|f| f.path.starts_with(&t.root)));
}

#[test]
fn claude_code_reads_agents_md_only_without_claude_files() {
    let t = Tree::new();
    write(&t.repo.join("AGENTS.md"), "agents");
    write(&t.cwd.join(".claude/AGENTS.md"), "nested agents");
    let files = resolve(&t.request(Agent::ClaudeCode));
    assert_eq!(
        read_at_start(&files),
        vec![t.repo.join("AGENTS.md"), t.cwd.join(".claude/AGENTS.md")]
    );

    write(&t.cwd.join("CLAUDE.local.md"), "local");
    let files = resolve(&t.request(Agent::ClaudeCode));
    assert_eq!(read_at_start(&files), vec![t.cwd.join("CLAUDE.local.md")]);
    assert_eq!(
        state_of(&files, &t.repo.join("AGENTS.md")),
        Some(FileState::ShadowedByClaudeMd)
    );

    let mut both = t.request(Agent::ClaudeCode);
    both.claude.agents_md = AgentsMdMode::ClaudeMdAndAgentsMd;
    assert_eq!(
        read_at_start(&resolve(&both)),
        vec![
            t.repo.join("AGENTS.md"),
            t.cwd.join(".claude/AGENTS.md"),
            t.cwd.join("CLAUDE.local.md"),
        ]
    );
}

#[test]
fn claude_code_excludes_and_size_limit() {
    let t = Tree::new();
    write(&t.repo.join("CLAUDE.md"), "repo");
    write(&t.cwd.join("CLAUDE.md"), &"x".repeat(2_000));
    write(&t.work.join("CLAUDE.md"), "work");
    let mut request = t.request(Agent::ClaudeCode);
    request.limits.max_file_bytes = 1_000;
    request.claude.excludes = vec!["**/work/CLAUDE.md".into()];
    let files = resolve(&request);
    assert_eq!(
        state_of(&files, &t.work.join("CLAUDE.md")),
        Some(FileState::Excluded)
    );
    assert_eq!(
        state_of(&files, &t.cwd.join("CLAUDE.md")),
        Some(FileState::TooLarge)
    );
    let p = preview(&request, &NoFilter);
    assert_eq!(p.text, "repo");
}

#[test]
fn codex_reads_home_override_then_one_file_per_folder_from_the_project_root() {
    let t = Tree::new();
    write(&t.codex_home.join("AGENTS.override.md"), "home override");
    write(&t.codex_home.join("AGENTS.md"), "home");
    write(&t.work.join("AGENTS.md"), "above the project");
    write(&t.repo.join("AGENTS.md"), "repo");
    write(&t.repo.join("CLAUDE.md"), "not for codex");
    write(&t.cwd.join("AGENTS.override.md"), "  \n");
    write(&t.cwd.join("TEAM.md"), "team");
    write(&t.cwd.join("AGENTS.md"), "pkg");
    let mut request = t.request(Agent::Codex);
    request.codex.fallback_filenames = vec!["TEAM.md".into()];

    let files = resolve(&request);
    assert_eq!(
        read_at_start(&files),
        vec![
            t.codex_home.join("AGENTS.override.md"),
            t.repo.join("AGENTS.md"),
            t.cwd.join("AGENTS.md"),
        ]
    );
    assert_eq!(
        state_of(&files, &t.codex_home.join("AGENTS.md")),
        Some(FileState::ShadowedInFolder)
    );
    assert_eq!(
        state_of(&files, &t.cwd.join("AGENTS.override.md")),
        Some(FileState::Empty)
    );
    assert_eq!(
        state_of(&files, &t.cwd.join("TEAM.md")),
        Some(FileState::ShadowedInFolder)
    );
    assert_eq!(state_of(&files, &t.work.join("AGENTS.md")), None);

    let p = preview(&request, &NoFilter);
    assert_eq!(p.text, "home override\n\nrepo\n\npkg");
    assert!(p.cut.is_none());

    fs::remove_file(t.cwd.join("AGENTS.md")).unwrap();
    assert_eq!(
        preview(&request, &NoFilter).text,
        "home override\n\nrepo\n\nteam"
    );
}

#[test]
fn codex_cuts_the_merged_text_at_its_limit() {
    let t = Tree::new();
    write(&t.codex_home.join("AGENTS.md"), &"a".repeat(60));
    write(&t.repo.join("AGENTS.md"), &"b".repeat(60));
    write(&t.cwd.join("AGENTS.md"), &"c".repeat(60));
    let mut request = t.request(Agent::Codex);
    request.codex.max_bytes = 100;
    let p = preview(&request, &NoFilter);
    assert_eq!(p.text.len(), 100);
    assert_eq!(p.text, format!("{}\n\n{}", "a".repeat(60), "b".repeat(38)));
    let Some(cut) = &p.cut else {
        panic!("the text is cut");
    };
    assert_eq!((cut.at, cut.limit, cut.dropped_bytes), (100, 100, 22));
    assert_eq!(
        p.sources[1].status,
        SourceStatus::Partial { kept_bytes: 38 }
    );
    assert_eq!(p.sources[2].status, SourceStatus::Left(Reason::AfterCut));
}

#[test]
fn codex_cut_reads_only_the_start_of_a_huge_file_and_keeps_characters_whole() {
    let t = Tree::new();
    // Two-byte letters: the limit falls inside one.
    write(&t.repo.join("AGENTS.md"), &"я".repeat(100_000));
    let mut request = t.request(Agent::Codex);
    request.agent_home = None;
    request.codex.max_bytes = 101;
    let p = preview(&request, &NoFilter);
    assert_eq!(p.text, "я".repeat(50));
    assert_eq!(p.cut.as_ref().map(|c| c.dropped_bytes), Some(200_000 - 100));
}

#[test]
fn preview_strips_block_comments_and_maps_every_segment_to_its_file() {
    let t = Tree::new();
    let text =
        "# Rules\n<!-- note for people only -->\nUse tabs.\n```\n<!-- kept in code -->\n```\n";
    write(&t.cwd.join("CLAUDE.md"), text);
    let p = preview(&t.request(Agent::ClaudeCode), &NoFilter);
    assert_eq!(
        p.text,
        "# Rules\nUse tabs.\n```\n<!-- kept in code -->\n```\n"
    );
    let source = p
        .sources
        .iter()
        .position(|s| s.path == t.cwd.join("CLAUDE.md"))
        .unwrap();
    assert!(
        p.sources[source]
            .warnings
            .contains(&Warning::CommentsRemoved)
    );
    for seg in &p.segments {
        let bytes = fs::read(&p.sources[seg.source].path).unwrap();
        assert_eq!(p.text.as_bytes()[seg.text.clone()], bytes[seg.file.clone()]);
    }
    assert_eq!(p.segments.len(), 2);
}

#[test]
fn imports_follow_depth_cycles_and_roots() {
    let t = Tree::new();
    write(
        &t.cwd.join("CLAUDE.md"),
        "main @docs/one.md @loop-a.md @nope.md @../../shared.md @../../../outside.md `@docs/skip.md`\n<!-- @hidden.md -->\n",
    );
    write(&t.cwd.join("docs/one.md"), "one @two.md");
    write(&t.cwd.join("docs/two.md"), "two @three.md");
    write(&t.cwd.join("docs/three.md"), "three @four.md");
    write(&t.cwd.join("docs/four.md"), "four @five.md");
    write(&t.cwd.join("docs/five.md"), "five");
    write(&t.cwd.join("loop-a.md"), "a @loop-b.md");
    write(&t.cwd.join("loop-b.md"), "b @loop-a.md");
    write(&t.cwd.join("hidden.md"), "hidden");
    write(&t.work.join("shared.md"), "shared");
    write(&t.root.join("outside.md"), "outside");
    write(
        &t.claude_home.join("CLAUDE.md"),
        "user @~/notes/mine.md @../../work/shared.md",
    );
    write(&t.home.join("notes/mine.md"), "mine");

    let p = preview(&t.request(Agent::ClaudeCode), &NoFilter);
    let status = |name: &str| -> Vec<SourceStatus> {
        p.sources
            .iter()
            .filter(|s| s.path.ends_with(name))
            .map(|s| s.status.clone())
            .collect()
    };
    assert_eq!(status("mine.md"), vec![SourceStatus::Included]);
    // A personal file may import from outside the project; a project file has to ask.
    assert_eq!(
        status("shared.md"),
        vec![
            SourceStatus::Included,
            SourceStatus::Left(Reason::Duplicate)
        ]
    );
    for name in ["one.md", "two.md", "three.md", "four.md"] {
        assert_eq!(status(name), vec![SourceStatus::Included], "{name}");
    }
    assert_eq!(status("five.md"), vec![SourceStatus::Left(Reason::TooDeep)]);
    assert_eq!(
        status("loop-a.md"),
        vec![SourceStatus::Included, SourceStatus::Left(Reason::Cycle)]
    );
    assert_eq!(status("nope.md"), vec![SourceStatus::Left(Reason::Missing)]);
    assert_eq!(
        status("outside.md"),
        vec![SourceStatus::Left(Reason::OutsideRoots)]
    );
    assert!(status("skip.md").is_empty());
    assert!(status("hidden.md").is_empty());
    assert_eq!(
        p.text,
        "user @~/notes/mine.md @../../work/shared.md\n\nmine\n\nshared\n\nmain @docs/one.md @loop-a.md @nope.md @../../shared.md @../../../outside.md `@docs/skip.md`\n\n\none @two.md\n\ntwo @three.md\n\nthree @four.md\n\nfour @five.md\n\na @loop-b.md\n\nb @loop-a.md"
    );
    let four = p
        .sources
        .iter()
        .find(|s| s.path.ends_with("four.md"))
        .unwrap();
    assert_eq!(four.depth, 4);
    assert_eq!(four.origin, Origin::Import);
}

#[test]
fn a_project_import_outside_the_project_needs_approval() {
    let t = Tree::new();
    write(&t.cwd.join("CLAUDE.md"), "@../../shared.md");
    write(&t.work.join("shared.md"), "shared");
    let p = preview(&t.request(Agent::ClaudeCode), &NoFilter);
    let shared = p
        .sources
        .iter()
        .find(|s| s.path.ends_with("shared.md"))
        .unwrap();
    assert_eq!(shared.status, SourceStatus::Left(Reason::NeedsApproval));
    assert_eq!(p.text, "@../../shared.md");
}

#[test]
fn unreadable_imports_are_marked_and_the_rest_still_builds() {
    let t = Tree::new();
    write(&t.cwd.join("CLAUDE.md"), "@bin.md @big.md\nafter");
    fs::write(t.cwd.join("bin.md"), [0xFF, 0xFE, 0x00, 0x41]).unwrap();
    write(&t.cwd.join("big.md"), &"z".repeat(5_000));
    let mut request = t.request(Agent::ClaudeCode);
    request.limits.max_file_bytes = 4_000;
    let p = preview(&request, &NoFilter);
    let status = |name: &str| {
        p.sources
            .iter()
            .find(|s| s.path.ends_with(name))
            .unwrap()
            .status
            .clone()
    };
    assert_eq!(status("bin.md"), SourceStatus::Left(Reason::NotUtf8));
    assert_eq!(
        status("big.md"),
        SourceStatus::Left(Reason::TooLarge {
            size: 5_000,
            limit: 4_000
        })
    );
    assert_eq!(p.text, "@bin.md @big.md\nafter");
}

#[test]
fn auto_memory_is_cut_to_its_first_lines_and_rule_front_matter_is_left_out() {
    let t = Tree::new();
    let memory = t.root.join("mem/MEMORY.md");
    let lines: String = (1..=300).map(|i| format!("- line {i}\n")).collect();
    write(&memory, &lines);
    write(
        &t.cwd.join(".claude/rules/r.md"),
        "---\ndescription: x\n---\nrule body\n",
    );
    let mut request = t.request(Agent::ClaudeCode);
    request.auto_memory = Some(memory.clone());
    request.project_root = None;
    let p = preview(&request, &NoFilter);
    let mem = p.sources.iter().find(|s| s.path == memory).unwrap();
    let kept: String = (1..=200).map(|i| format!("- line {i}\n")).collect();
    assert_eq!(
        mem.status,
        SourceStatus::Partial {
            kept_bytes: kept.len()
        }
    );
    assert!(p.text.ends_with(&kept));
    assert!(p.text.starts_with("rule body\n\n\n- line 1\n"));
}

#[test]
fn on_demand_files_are_listed_with_a_cut_warning() {
    let t = Tree::new();
    write(&t.cwd.join("deep/CLAUDE.md"), &"é".repeat(50));
    let mut request = t.request(Agent::ClaudeCode);
    request.limits.on_demand_chars = 40;
    let p = preview(&request, &NoFilter);
    let deep = p
        .sources
        .iter()
        .find(|s| s.path.ends_with("deep/CLAUDE.md"))
        .unwrap();
    assert_eq!(deep.status, SourceStatus::Later);
    assert_eq!(
        deep.warnings,
        vec![Warning::OnDemandCut {
            chars: 50,
            limit: 40
        }]
    );
    assert_eq!(p.text, "");
}

#[test]
fn save_keeps_crlf_and_bom_and_refuses_a_changed_file() {
    let t = Tree::new();
    let path = t.repo.join("CLAUDE.md");
    fs::write(&path, b"\xEF\xBB\xBFone\r\ntwo\r\n").unwrap();
    let roots = WriteRoots::new(vec![t.repo.clone()]).unwrap();
    let doc = read_file(&path, &roots, &NoFilter).unwrap();
    assert_eq!(doc.text, "one\ntwo\n");
    assert_eq!(doc.line_ending, LineEnding::Crlf);
    assert!(doc.bom);

    let saved = save_file(&path, &roots, "one\ntwo\nthree\n", Some(&doc.fingerprint)).unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        b"\xEF\xBB\xBFone\r\ntwo\r\nthree\r\n"
    );
    assert_eq!(
        saved.fingerprint,
        Fingerprint::of(&fs::read(&path).unwrap())
    );

    // Someone else edits the file: the stale fingerprint is refused and nothing changes.
    fs::write(&path, b"changed elsewhere").unwrap();
    let err = save_file(&path, &roots, "mine", Some(&saved.fingerprint)).unwrap_err();
    assert!(matches!(err, Error::Conflict(_)), "{err:?}");
    assert_eq!(fs::read(&path).unwrap(), b"changed elsewhere");

    // A new file must not exist yet.
    let err = save_file(&path, &roots, "new", None).unwrap_err();
    assert!(matches!(err, Error::Conflict(_)), "{err:?}");
    let created = t.repo.join(".claude/CLAUDE.md");
    save_file(&created, &roots, "fresh\n", None).unwrap();
    assert_eq!(fs::read(&created).unwrap(), b"fresh\n");
    // No temporary files are left behind.
    let names: Vec<String> = fs::read_dir(t.repo.join(".claude"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["CLAUDE.md"]);
}

#[test]
fn save_refuses_paths_outside_the_roots() {
    let t = Tree::new();
    let roots = WriteRoots::new(vec![t.repo.clone()]).unwrap();
    write(&t.work.join("CLAUDE.md"), "x");
    for path in [
        t.work.join("CLAUDE.md"),
        t.repo.join("..").join("CLAUDE.md"),
        t.repo.join("notes.txt"),
        t.repo.join("CON.md"),
        PathBuf::from("relative/CLAUDE.md"),
    ] {
        let err = save_file(&path, &roots, "x", None).unwrap_err();
        assert!(
            matches!(err, Error::PathNotAllowed { .. }),
            "{path:?}: {err:?}"
        );
    }
    assert_eq!(fs::read(t.work.join("CLAUDE.md")).unwrap(), b"x");
    assert!(read_file(&t.work.join("CLAUDE.md"), &roots, &NoFilter).is_err());
}
