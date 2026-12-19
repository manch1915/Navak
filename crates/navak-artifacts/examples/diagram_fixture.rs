//! Produces a display page for the offline browser smoke check.

use std::{error::Error, path::PathBuf};

use navak_artifacts::{ArtifactKind, ArtifactStore, Limits};

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args_os().skip(1);
    let root = PathBuf::from(arguments.next().ok_or("expected a new fixture directory")?);
    if arguments.next().is_some() {
        return Err("expected only the fixture directory".into());
    }
    // Require a fresh directory so a test can never open an existing artifact library.
    std::fs::create_dir(&root)?;
    let store = ArtifactStore::open(root, Limits::default())?;
    let diagram = store.create(
        "Diagram fixture",
        ArtifactKind::Mermaid,
        "flowchart LR\nA[Start] --> B[Finish]",
        Some("browser-smoke"),
    )?;
    let page = store.prepare_display(&diagram.id, Some(1))?;
    println!("{}", page.folder.join("index.html").display());
    Ok(())
}
