//! `navak files …` and `navak handoff`: the file tree of a session's folder and handing a
//! session over to another agent, for checking the engine's methods by hand.

use std::io::Write as _;
use std::process::ExitCode;

use anyhow::Context as _;
use navak_core::model::AgentKind;
use navak_ipc::{
    Client, Event, FileContent, FileKind, FileListing, FileMark, FilesList, FilesRead,
};

use crate::args::{FilesAction, HandoffArgs};
use crate::commands::{print_json, resolve};

/// `navak files …`.
pub(crate) async fn files(client: &Client, action: FilesAction) -> anyhow::Result<ExitCode> {
    match action {
        FilesAction::List {
            id,
            path,
            limit,
            json,
        } => {
            let session = resolve(client, &id).await?;
            let mut cursor = None;
            loop {
                let page = client
                    .files_list(FilesList {
                        session_id: session.id.clone(),
                        path: path.clone(),
                        cursor,
                        limit,
                    })
                    .await?;
                if json {
                    print_json(&page)?;
                } else {
                    print!("{}", listing_text(&page));
                }
                match page.next_cursor {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
        }
        FilesAction::Read {
            id,
            path,
            offset,
            page_bytes,
            page,
            json,
        } => {
            let session = resolve(client, &id).await?;
            let mut offset = Some(offset);
            let mut out = std::io::stdout().lock();
            while let Some(at) = offset {
                let read = client
                    .files_read(FilesRead {
                        session_id: session.id.clone(),
                        path: path.clone(),
                        offset: Some(at),
                        page_bytes,
                    })
                    .await?;
                if json {
                    print_json(&read)?;
                } else {
                    match &read.content {
                        FileContent::Text { text, .. } => out.write_all(text.as_bytes())?,
                        FileContent::Binary { data } => {
                            let bytes = navak_agents::base64::decode(data)
                                .context("the engine sent bad base64")?;
                            out.write_all(&bytes)?;
                        }
                    }
                }
                offset = if page { None } else { read.next_offset };
            }
            out.flush()?;
        }
        FilesAction::Watch { id, path } => {
            let session = resolve(client, &id).await?;
            let mut events = client.events();
            client.files_watch(session.id.clone(), path).await?;
            eprintln!("watching; Ctrl+C to stop");
            loop {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => break,
                    event = events.next() => match event {
                        Some(Event::FilesChanged { path, names, rescan, .. }) => {
                            let dir = if path.is_empty() { "." } else { path.as_str() };
                            if rescan {
                                println!("{dir}: read again");
                            } else {
                                println!("{dir}: {}", names.join(", "));
                            }
                        }
                        Some(_) => {}
                        None => break,
                    },
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn mark_char(mark: Option<FileMark>) -> char {
    match mark {
        None => ' ',
        Some(FileMark::Modified) => 'M',
        Some(FileMark::Added) => 'A',
        Some(FileMark::Deleted) => 'D',
        Some(FileMark::Renamed) => 'R',
        Some(FileMark::Copied) => 'C',
        Some(FileMark::TypeChanged) => 'T',
        Some(FileMark::Untracked) => '?',
        Some(FileMark::Conflicted) => 'U',
        Some(FileMark::Other) => '*',
    }
}

/// One line per entry: git mark, kind, size, name.
pub(crate) fn listing_text(page: &FileListing) -> String {
    let mut out = String::new();
    for node in &page.nodes {
        let kind = match node.kind {
            FileKind::Dir => "dir ",
            FileKind::File => "file",
            FileKind::Link => "link",
            FileKind::DirLink => "dlnk",
            FileKind::Other => "?   ",
        };
        let size = node.size.map(|s| s.to_string()).unwrap_or_default();
        let inside = if node.marks_inside { "*" } else { " " };
        let ignored = if node.ignored { "  (ignored)" } else { "" };
        out.push_str(&format!(
            "{}{inside} {kind} {size:>10}  {}{ignored}\n",
            mark_char(node.git),
            node.name
        ));
    }
    if page.next_cursor.is_none() {
        out.push_str(&format!("{} entries", page.total));
        if page.truncated {
            out.push_str(", more not read");
        }
        if page.skipped > 0 {
            out.push_str(&format!(", {} with unreadable names", page.skipped));
        }
        out.push('\n');
    }
    out
}

/// `navak handoff <id> --to <agent> [--yes]`.
pub(crate) async fn handoff(client: &Client, args: HandoffArgs) -> anyhow::Result<ExitCode> {
    let to = match args.to.as_str() {
        "claude" => AgentKind::Claude,
        "codex" => AgentKind::Codex,
        other => anyhow::bail!("unknown agent {other:?}: claude or codex"),
    };
    let session = resolve(client, &args.id).await?;
    if !args.yes {
        let preview = client.handoff_preview(session.id, to).await?;
        if args.json {
            print_json(&preview)?;
        } else {
            print!("{}", preview.text);
            eprintln!(
                "\n{} bytes{}{}; run again with --yes to create the session",
                preview.text.len(),
                if preview.truncated {
                    ", cut to fit"
                } else {
                    ""
                },
                if preview.redacted > 0 {
                    format!(", {} values masked", preview.redacted)
                } else {
                    String::new()
                }
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    let text = match &args.text_file {
        Some(file) => std::fs::read_to_string(file)
            .with_context(|| format!("cannot read {}", file.display()))?,
        None => client.handoff_preview(session.id.clone(), to).await?.text,
    };
    let operation = args.operation_id.unwrap_or_else(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("cli-{}-{nanos}", std::process::id())
    });
    let done = client
        .handoff_create(session.id, to, text, operation)
        .await?;
    if args.json {
        print_json(&done)?;
    } else {
        println!(
            "{} {}{}",
            if done.already_done {
                "already made"
            } else {
                "created"
            },
            done.session.id,
            done.session
                .handoff_from
                .as_ref()
                .map(|from| format!(" (from {from})"))
                .unwrap_or_default()
        );
    }
    if done.secret_like {
        eprintln!("note: the text holds a value that looks like a secret; it was sent as written");
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use navak_ipc::FileNode;

    use super::*;

    #[test]
    fn a_listing_should_show_marks_kinds_and_the_count() {
        let page = FileListing {
            root: r"C:\p".to_owned(),
            path: String::new(),
            nodes: vec![
                FileNode {
                    name: "src".to_owned(),
                    path: "src".to_owned(),
                    kind: FileKind::Dir,
                    size: None,
                    ignored: false,
                    git: None,
                    marks_inside: true,
                },
                FileNode {
                    name: "a.rs".to_owned(),
                    path: "a.rs".to_owned(),
                    kind: FileKind::File,
                    size: Some(12),
                    ignored: false,
                    git: Some(FileMark::Modified),
                    marks_inside: false,
                },
                FileNode {
                    name: "target".to_owned(),
                    path: "target".to_owned(),
                    kind: FileKind::Dir,
                    size: None,
                    ignored: true,
                    git: None,
                    marks_inside: false,
                },
            ],
            next_cursor: None,
            total: 3,
            truncated: false,
            skipped: 0,
            git: true,
        };

        assert_eq!(
            listing_text(&page),
            " * dir              src\n\
             M  file         12  a.rs\n\
             \x20  dir              target  (ignored)\n\
             3 entries\n"
        );
    }
}
