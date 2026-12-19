//! `navak notes`: the notes folder, for checking `notes.*` by hand.

use std::fmt::Write as _;
use std::io::Read as _;
use std::process::ExitCode;

use anyhow::Context as _;
use navak_core::model::SessionId;
use navak_ipc::{CaptureNote, Client, ListNotes, NoteHits, NoteList, SearchNotes};

use crate::args::NotesAction;
use crate::commands::print_json;
use crate::format::table;

/// `navak notes <action>`.
pub(crate) async fn notes(client: &Client, action: NotesAction) -> anyhow::Result<ExitCode> {
    match action {
        NotesAction::List {
            folder,
            limit,
            offset,
            json,
        } => {
            let list = client
                .notes_list(ListNotes {
                    folder,
                    offset,
                    limit,
                })
                .await?;
            if json {
                print_json(&list)?;
            } else {
                print!("{}", list_text(&list));
            }
        }
        NotesAction::Search { query, limit, json } => {
            let hits = client
                .notes_search(SearchNotes {
                    query: query.join(" "),
                    limit,
                })
                .await?;
            if json {
                print_json(&hits)?;
            } else {
                print!("{}", hits_text(&hits));
            }
        }
        NotesAction::Read { path, json } => {
            let note = client.notes_read(path).await?;
            if json {
                print_json(&note)?;
            } else {
                print!("{}", note.text);
                if !note.text.ends_with('\n') {
                    println!();
                }
            }
        }
        NotesAction::Capture {
            text,
            title,
            folder,
            tag,
            session,
            preview,
        } => {
            let text = match text {
                Some(text) if text != "-" => text,
                _ => {
                    let mut text = String::new();
                    std::io::stdin()
                        .read_to_string(&mut text)
                        .context("could not read the text from stdin")?;
                    text
                }
            };
            let done = client
                .notes_capture(CaptureNote {
                    text,
                    title,
                    folder,
                    tags: tag,
                    session_id: session.map(SessionId),
                    preview,
                })
                .await?;
            if done.written {
                println!("saved: {}", done.path);
            } else {
                println!("would be saved as {}:\n{}", done.path, done.text);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `navak instructions`: print an instruction file, or replace it with stdin.
pub(crate) async fn instructions(
    client: &Client,
    agents: bool,
    session: Option<String>,
    write_base: Option<String>,
) -> anyhow::Result<ExitCode> {
    let file = if agents {
        navak_ipc::InstructionsFile::AgentsMd
    } else {
        navak_ipc::InstructionsFile::ClaudeMd
    };
    let place = match session {
        Some(id) => navak_ipc::InstructionsPlace::Project {
            session_id: SessionId(id),
        },
        None => navak_ipc::InstructionsPlace::Global,
    };
    match write_base {
        Some(base) => {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .context("could not read the text from stdin")?;
            let done = client
                .instructions_write(navak_ipc::WriteInstructions {
                    file,
                    place,
                    text,
                    base,
                })
                .await?;
            println!("saved: {} ({})", done.path, done.fingerprint);
            if let Some(backup) = done.backup {
                println!("previous text: {backup}");
            }
        }
        None => {
            let view = client
                .instructions_read(navak_ipc::ReadInstructions { file, place })
                .await?;
            println!("# {} ({})", view.path, view.fingerprint);
            print!("{}", view.text);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// A table of the notes, with what the walk left out below it.
pub(crate) fn list_text(list: &NoteList) -> String {
    let rows: Vec<[String; 3]> = list
        .notes
        .iter()
        .map(|n| [n.path.clone(), n.title.clone(), n.tags.join(", ")])
        .collect();
    let mut out = table(["PATH", "TITLE", "TAGS"], &rows);
    let _ = writeln!(
        out,
        "{} of {} notes in {}",
        list.notes.len(),
        list.total,
        list.root
    );
    if list.skipped > 0 {
        let _ = writeln!(out, "{} files left out", list.skipped);
    }
    if list.limited {
        out.push_str("the folder is larger than one walk reads; some notes are missing\n");
    }
    out
}

/// The hits, each with its line of text.
pub(crate) fn hits_text(hits: &NoteHits) -> String {
    let mut out = String::new();
    for h in &hits.hits {
        let _ = writeln!(out, "{}  {}", h.path, h.title);
        if !h.snippet.is_empty() {
            let _ = writeln!(out, "    {}", h.snippet);
        }
    }
    if hits.hits.is_empty() {
        out.push_str("nothing found\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use navak_ipc::{NoteHit, NoteSummary};

    use super::*;

    #[test]
    fn a_list_should_show_paths_titles_and_what_is_missing() {
        let list = NoteList {
            root: r"C:\notes".to_owned(),
            notes: vec![NoteSummary {
                path: "a/B.md".to_owned(),
                title: "B".to_owned(),
                note_type: None,
                tags: vec!["x".to_owned(), "y".to_owned()],
                modified: None,
            }],
            total: 3,
            skipped: 1,
            limited: true,
        };

        let text = list_text(&list);

        assert!(text.contains("a/B.md") && text.contains("x, y"), "{text}");
        assert!(text.contains(r"1 of 3 notes in C:\notes"), "{text}");
        assert!(text.contains("1 files left out") && text.contains("some notes are missing"));
    }

    #[test]
    fn hits_should_show_the_line_around_the_match() {
        let hits = NoteHits {
            hits: vec![NoteHit {
                path: "G.md".to_owned(),
                title: "G".to_owned(),
                snippet: "milk and bread".to_owned(),
            }],
            limited: false,
        };

        assert_eq!(hits_text(&hits), "G.md  G\n    milk and bread\n");
        assert_eq!(hits_text(&NoteHits::default()), "nothing found\n");
    }
}
