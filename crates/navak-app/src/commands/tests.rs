//! The registry against the sources and the key map, and `docs/KEYS.md`
//! against the key map.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::keymap::{self, all_bindings, clashes, is_ctrl_alt};
use super::{COMMANDS, Group, SERVICE, Situation, Spec, When, available, spec_of};
use crate::i18n::Language;

fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        panic!("cannot read {}", dir.display());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            // The gallery is a development tool with its own actions.
            if path.file_name().is_some_and(|name| name == "bin") {
                continue;
            }
            source_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Every action declared with `actions!` in the window's sources, as
/// `namespace::Name`.
fn declared_actions() -> BTreeSet<String> {
    let mut files = Vec::new();
    source_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    // Spelled in two parts so this file holds no declaration to find.
    let marker = concat!("actions", "!(");
    let mut names = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut rest = text.as_str();
        while let Some(at) = rest.find(marker) {
            let after = &rest[at + marker.len()..];
            let Some(comma) = after.find(',') else { break };
            let namespace = after[..comma].trim().to_owned();
            let Some(open) = after.find('[') else { break };
            let Some(close) = after[open..].find(']') else {
                break;
            };
            let body = &after[open + 1..open + close];
            for line in body.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with("//") {
                    continue;
                }
                for name in line.split(',') {
                    let name = name.trim();
                    if !name.is_empty() {
                        names.insert(format!("{namespace}::{name}"));
                    }
                }
            }
            rest = &after[open + close..];
        }
    }
    names
}

#[test]
fn every_declared_action_is_a_command_or_a_service_action() {
    let declared = declared_actions();
    assert!(
        declared.len() > 50,
        "the source scan found {}",
        declared.len()
    );
    let commands: BTreeSet<String> = COMMANDS.iter().map(|s| s.id().to_owned()).collect();
    let service: BTreeSet<String> = SERVICE.iter().map(|a| a.name().to_owned()).collect();
    assert_eq!(commands.len(), COMMANDS.len(), "a command is listed twice");
    assert_eq!(
        service.len(),
        SERVICE.len(),
        "a service action is listed twice"
    );
    let both: Vec<_> = commands.intersection(&service).collect();
    assert!(
        both.is_empty(),
        "both a command and a service action: {both:?}"
    );
    let missing: Vec<_> = declared
        .iter()
        .filter(|name| !commands.contains(*name) && !service.contains(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "declared with actions! but in neither commands::COMMANDS nor commands::SERVICE: {missing:?}"
    );
    let stale: Vec<_> = commands
        .union(&service)
        .filter(|name| !declared.contains(*name))
        .collect();
    assert!(stale.is_empty(), "listed but not declared: {stale:?}");
}

#[test]
fn the_source_scan_finds_a_planted_action() {
    // The scan must see actions of a new module, or the test above proves
    // nothing: the registry's own actions are declared in this crate too.
    let declared = declared_actions();
    for name in [
        "palette::OpenPalette",
        "side_panel::ConfirmCancel",
        "feed::FeedSelectNext",
    ] {
        assert!(declared.contains(name), "{name}");
    }
}

#[test]
fn every_action_has_a_name_in_both_languages() {
    let all: BTreeSet<&str> = COMMANDS
        .iter()
        .map(|s| s.id())
        .chain(SERVICE.iter().map(|a| a.name()))
        .collect();
    for language in [Language::English, Language::Russian] {
        let strings = language.strings();
        let texts: BTreeSet<&str> = strings.palette.actions.iter().map(|t| t.id).collect();
        assert_eq!(
            texts.len(),
            strings.palette.actions.len(),
            "{language:?}: an action is named twice"
        );
        let missing: Vec<_> = all.difference(&texts).collect();
        assert!(
            missing.is_empty(),
            "{language:?} lacks names of {missing:?}"
        );
        let extra: Vec<_> = texts.difference(&all).collect();
        assert!(extra.is_empty(), "{language:?} names unknown {extra:?}");
        for text in strings.palette.actions {
            assert!(!text.title.is_empty(), "{language:?}: {}", text.id);
        }
        assert!(strings.palette.groups.iter().all(|g| !g.is_empty()));
    }
}

#[test]
fn conditions_follow_the_situation() {
    use crate::side_panel::Tab;
    let nothing = Situation::default();
    let shown: Vec<_> = available(nothing).collect();
    assert!(shown.iter().all(|spec| spec.when == When::Always));
    assert!(spec_of("sidebar::TogglePin").is_some_and(|s| s.group == Group::Session));
    assert!(!shown.iter().any(|spec| spec.id() == "sidebar::TogglePin"));
    let all = Situation {
        selected: true,
        open: true,
        side_tab: None,
        panes: 4,
    };
    let ids: BTreeSet<_> = [Tab::Mcp, Tab::Resources, Tab::Browser]
        .into_iter()
        .flat_map(|tab| {
            available(Situation {
                side_tab: Some(tab),
                ..all
            })
        })
        .map(Spec::id)
        .collect();
    assert_eq!(ids.len(), COMMANDS.len());
    // The split's commands come with the panes they act on.
    let two = Situation {
        panes: 2,
        ..Situation::default()
    };
    let ids: Vec<_> = available(two).map(Spec::id).collect();
    assert!(ids.contains(&"split::FocusPane2") && !ids.contains(&"split::FocusPane3"));
}

#[test]
fn the_palette_lists_only_actions_of_the_visible_side_tab() {
    use crate::commands::model::Choice;
    use crate::side_panel::Tab;

    let servers = [
        "PanelRestart",
        "PanelStop",
        "PanelRelease",
        "PanelPreviewImport",
        "PanelConnections",
    ];
    let resources = ["PanelSleep", "PanelKill", "PanelSort"];
    for tab in [
        None,
        Some(Tab::Mcp),
        Some(Tab::Resources),
        Some(Tab::Browser),
    ] {
        let corpus = crate::palette_view::corpus(
            Language::English.strings(),
            Situation {
                side_tab: tab,
                ..Default::default()
            },
            [],
        );
        for (names, owner) in [
            (&servers[..], Tab::Mcp),
            (&resources[..], Tab::Resources),
            (&["PickPreviewElement"][..], Tab::Browser),
        ] {
            for name in names {
                let id = format!("side_panel::{name}");
                let listed = corpus
                    .entries
                    .iter()
                    .any(|entry| matches!(entry.choice, Choice::Command(action) if action == id));
                assert_eq!(listed, tab == Some(owner), "{id} on {tab:?}");
            }
        }
    }
}

#[test]
fn every_bound_action_is_known_and_every_context_named() {
    let known: BTreeSet<&str> = COMMANDS
        .iter()
        .map(|s| s.id())
        .chain(SERVICE.iter().map(|a| a.name()))
        .collect();
    for row in keymap::rows(&all_bindings()) {
        assert!(
            known.contains(row.action),
            "{} is bound but not registered",
            row.action
        );
        for language in [Language::English, Language::Russian] {
            let strings = language.strings();
            assert!(
                strings
                    .palette
                    .contexts
                    .iter()
                    .any(|(id, _)| *id == row.context),
                "{language:?} has no name for the context {:?}",
                row.context
            );
        }
    }
}

#[test]
fn every_ctrl_alt_binding_is_in_the_palette() {
    // On layouts with AltGr, Ctrl+Alt+letter types in a text field instead
    // of reaching the binding: the palette is the second path.
    let mut seen = 0;
    for binding in all_bindings().iter().filter(|b| is_ctrl_alt(b)) {
        seen += 1;
        let name = binding.action().name();
        assert!(
            spec_of(name).is_some(),
            "{name} on Ctrl+Alt has no palette command"
        );
    }
    assert!(seen >= 8, "found {seen} Ctrl+Alt bindings");
}

#[test]
fn the_window_keys_have_no_clashes() {
    let found = clashes(&all_bindings());
    assert!(
        found.is_empty(),
        "key clashes without an exception: {found:#?}"
    );
}

#[test]
fn the_clash_check_catches_a_planted_clash() {
    use gpui_kit::KeyBinding;
    let mut bindings = all_bindings();
    // The same keys in the same context, and in a context that holds the
    // other one.
    bindings.push(KeyBinding::new(
        "ctrl-alt-p",
        super::ShowKeys,
        Some(crate::sidebar::WINDOW_CONTEXT),
    ));
    bindings.push(KeyBinding::new(
        "f2",
        super::ShowKeys,
        Some("SessionSidebar || SessionFeed"),
    ));
    let found = clashes(&bindings);
    assert_eq!(found.len(), 2, "{found:#?}");
    assert!(found.iter().any(|c| c.keys == "Ctrl+Alt+P"));
    assert!(found.iter().any(|c| c.keys == "F2"));
}

#[test]
fn the_palette_keys_are_bound_on_the_window() {
    let rows = keymap::rows(&all_bindings());
    for (keys, action) in [
        ("Ctrl+K", "palette::OpenPalette"),
        ("Ctrl+Shift+P", "palette::OpenPalette"),
        ("Ctrl+/", "palette::ShowKeys"),
    ] {
        let found: Vec<_> = rows.iter().filter(|row| row.keys == keys).collect();
        assert_eq!(found.len(), 1, "{keys}: {found:?}");
        assert_eq!(found[0].action, action);
        assert_eq!(found[0].context, crate::sidebar::WINDOW_CONTEXT);
    }
}

fn keys_md_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/KEYS.md")
}

#[test]
fn keys_md_is_current() {
    let made = keymap::markdown(Language::Russian.strings(), &all_bindings());
    let path = keys_md_path();
    if std::env::var_os("NAVAK_UPDATE_KEYS").is_some() {
        std::fs::write(&path, &made).unwrap_or_else(|error| panic!("{error}"));
        return;
    }
    let on_disk = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        on_disk == made,
        "docs/KEYS.md is not the key map: run `NAVAK_UPDATE_KEYS=1 cargo test -p navak-app --lib keys_md_is_current`"
    );
}

#[test]
fn keys_md_changes_with_a_new_binding() {
    use gpui_kit::KeyBinding;
    let strings = Language::Russian.strings();
    let before = keymap::markdown(strings, &all_bindings());
    let mut more = all_bindings();
    more.push(KeyBinding::new(
        "ctrl-shift-y",
        super::ShowKeys,
        Some(crate::sidebar::WINDOW_CONTEXT),
    ));
    assert_ne!(keymap::markdown(strings, &more), before);
}
