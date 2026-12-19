//! Serializes local changes in action order and observes atomic replacements by the engine.

use std::path::{Path, PathBuf};

use gpui_kit::App;
use navak_remote::{
    Clock as _, SystemClock,
    theme::{self, LookEdit},
};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use tokio::sync::{mpsc, watch};

use super::{Saved, apply_observed, read};

pub(super) enum Request {
    Reload,
    Edit { edit: LookEdit, generation: u64 },
}

// A failed write leaves the old value on disk. Ignore that value until
// a later file change or successful local write replaces it.
fn suppress<T: PartialEq>(saved: &mut Option<T>, failed: &mut Option<T>) {
    if *failed == *saved {
        *saved = None;
    } else {
        *failed = None;
    }
}

pub(super) fn start<W: Send + 'static>(
    path: PathBuf,
    cx: &mut App,
    watch: impl FnOnce(&Path, mpsc::WeakUnboundedSender<Request>) -> notify::Result<W> + Send + 'static,
) -> mpsc::UnboundedSender<Request> {
    let (tx, mut requests) = mpsc::unbounded_channel();
    let observer = tx.downgrade();
    let (updates, mut observed) = watch::channel(None::<(u64, Saved)>);
    cx.background_executor()
        .spawn(async move {
            // Watch the directory: replacing a file would detach a watch on the old file.
            let _watcher = match watch(&path, observer) {
                Ok(watcher) => Some(watcher),
                Err(error) => {
                    tracing::warn!(%error, "cannot observe theme changes");
                    None
                }
            };
            let mut generation = 0;
            let mut failed = Saved::default();
            loop {
                // The initial read after registration also covers changes during window startup.
                {
                    let mut saved = read(&path);
                    suppress(&mut saved.theme, &mut failed.theme);
                    suppress(&mut saved.accent, &mut failed.accent);
                    suppress(&mut saved.tint, &mut failed.tint);
                    updates.send_if_modified(|previous| {
                        let next = Some((generation, saved));
                        if *previous == next {
                            return false;
                        }
                        *previous = next;
                        true
                    });
                }
                match requests.recv().await {
                    None => return,
                    Some(Request::Reload) => {}
                    Some(Request::Edit {
                        edit,
                        generation: latest,
                    }) => {
                        generation = latest;
                        let result = theme::edit(&path, edit, SystemClock.now());
                        let stale = if result.is_err() {
                            read(&path)
                        } else {
                            Saved::default()
                        };
                        if edit.theme.is_some() {
                            failed.theme = stale.theme;
                        }
                        if edit.accent.is_some() {
                            failed.accent = stale.accent;
                        }
                        if edit.tint.is_some() {
                            failed.tint = stale.tint;
                        }
                        if let Err(error) = result {
                            tracing::warn!(%error, "cannot keep the look");
                        }
                    }
                }
            }
        })
        .detach();
    cx.spawn(async move |cx| {
        while observed.changed().await.is_ok() {
            let next = *observed.borrow_and_update();
            if let Some((generation, choice)) = next {
                cx.update(|cx| apply_observed(generation, choice, cx));
            }
        }
    })
    .detach();
    tx
}

pub(super) fn watch_file(
    path: &Path,
    sender: mpsc::WeakUnboundedSender<Request>,
) -> notify::Result<RecommendedWatcher> {
    let directory = path
        .parent()
        .ok_or_else(|| notify::Error::generic("missing appearance directory"))?;
    std::fs::create_dir_all(directory)?;
    let name = path.file_name().map(ToOwned::to_owned);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        let needs_reload = match event {
            Ok(event) => {
                event.need_rescan()
                    || (!matches!(event.kind, EventKind::Access(_))
                        && event.paths.iter().any(|p| p.file_name() == name.as_deref()))
            }
            Err(_) => true,
        };
        if needs_reload && let Some(sender) = sender.upgrade() {
            let _ = sender.send(Request::Reload);
        }
    })?;
    watcher.watch(directory, RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replacing_the_saved_file_wakes_an_open_window() {
        let home = tempfile::tempdir().unwrap();
        let path = theme::appearance_path(home.path());
        // The engine replaces an existing preference file while the window is open.
        theme::edit(
            &path,
            LookEdit {
                theme: Some(navak_core::appearance::UiTheme::Light),
                ..Default::default()
            },
            4,
        )
        .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _watcher = watch_file(&path, tx.downgrade()).unwrap();
        theme::edit(
            &path,
            LookEdit {
                theme: Some(navak_core::appearance::UiTheme::Dark),
                ..Default::default()
            },
            5,
        )
        .unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap();
        assert!(matches!(event, Some(Request::Reload)));
        assert_eq!(read(&path).theme, Some(crate::theme::ThemeChoice::Dark));
    }
}
