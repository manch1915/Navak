use webview2_com::HistoryChangedEventHandler;

use super::*;
use crate::{NavigationAction, wire::Navigation};

enum Progress {
    Document(bool),
    History,
}

fn timed_out(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<Refused>()
        .is_some_and(|e| e.0 == "timeout")
}

impl Session<'_> {
    fn navigation_state(&self, view: &ICoreWebView2, rejected: bool) -> Result<Navigation> {
        let source = browser_proto::artifact_policy::url(view)?;
        let mut back = BOOL::default();
        let mut forward = BOOL::default();
        // SAFETY: read the current top-level controller's history on its own STA.
        unsafe {
            view.CanGoBack(&mut back)?;
            view.CanGoForward(&mut forward)?;
        }
        Ok(Navigation {
            address: self.origin.display_address(&source),
            can_back: back.as_bool(),
            can_forward: forward.as_bool(),
            rejected,
        })
    }

    pub(super) fn navigate(
        &self,
        view: &ICoreWebView2,
        action: NavigationAction,
        deadline: Instant,
        mut poll: impl FnMut() -> Result<()>,
    ) -> Result<Navigation> {
        let mut current = self.navigation_state(view, false)?;
        let target = match &action {
            NavigationAction::Read => return Ok(current),
            NavigationAction::Back if !current.can_back => {
                current.rejected = true;
                return Ok(current);
            }
            NavigationAction::Forward if !current.can_forward => {
                current.rejected = true;
                return Ok(current);
            }
            NavigationAction::Visit(address) => {
                let Some(url) = self.origin.resolve_address(address) else {
                    current.rejected = true;
                    return Ok(current);
                };
                if self.origin.display_address(url.as_str()) == current.address {
                    return Ok(current);
                }
                Some(String::from(url))
            }
            _ => None,
        };
        let history = target.is_none();
        let entry = if history {
            let cursor = match history::Cursor::read(view, deadline, &mut poll) {
                Ok(cursor) => cursor,
                Err(e) if timed_out(&e) => None,
                Err(e) => return Err(e),
            };
            let destination = cursor.and_then(|c| {
                if matches!(action, NavigationAction::Back) {
                    c.previous
                } else {
                    c.next
                }
            });
            if destination.is_none() {
                return self.navigation_state(view, true);
            }
            destination
        } else {
            None
        };
        let first = Rc::new(Cell::new(None));
        let cancelled = Rc::new(Cell::new(false));
        let (tx, rx) = channel();
        let mut starting = 0;
        let mut completed = 0;
        let mut changed = 0;
        // SAFETY: listeners and the one navigation command run on this view's STA.
        // A cross-document traversal completes by ID, including redirects. For a
        // fragment or History API traversal WebView2 may only report HistoryChanged.
        unsafe {
            let expected = target.clone();
            let tracked = first.clone();
            let stopping = cancelled.clone();
            view.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args
                        && tracked.get().is_none()
                    {
                        let matches = if let Some(expected) = &expected {
                            policy::string(|out| args.Uri(out))? == *expected
                        } else {
                            let mut kind = COREWEBVIEW2_NAVIGATION_KIND::default();
                            args.cast::<ICoreWebView2NavigationStartingEventArgs3>()?
                                .NavigationKind(&mut kind)?;
                            kind == COREWEBVIEW2_NAVIGATION_KIND_BACK_OR_FORWARD
                        };
                        if matches {
                            let mut id = 0;
                            args.NavigationId(&mut id)?;
                            tracked.set(Some(id));
                            if stopping.get() {
                                args.SetCancel(true)?;
                            }
                        }
                    }
                    Ok(())
                })),
                &mut starting,
            )?;
            let finished = tx.clone();
            let tracked = first.clone();
            view.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let mut id = 0;
                        args.NavigationId(&mut id)?;
                        if tracked.get() == Some(id) {
                            let mut success = BOOL::default();
                            args.IsSuccess(&mut success)?;
                            let _ = finished.send(Progress::Document(success.as_bool()));
                        }
                    }
                    Ok(())
                })),
                &mut completed,
            )?;
            let expected = target.clone();
            view.add_HistoryChanged(
                &HistoryChangedEventHandler::create(Box::new(move |view, _| {
                    if first.get().is_none()
                        && let Some(view) = view
                    {
                        let source = browser_proto::artifact_policy::url(&view)?;
                        if expected.as_ref().is_none_or(|url| url == &source) {
                            let _ = tx.send(Progress::History);
                        }
                    }
                    Ok(())
                })),
                &mut changed,
            )?;
            self.history_move.requested.set(history);
            self.history_move.rejected.set(false);
            let result = (|| -> Result<bool> {
                let started = match (entry, target) {
                    (Some(id), None) => history::traverse(view, id, deadline, &mut poll)?,
                    (None, Some(url)) => view.Navigate(&HSTRING::from(url)).is_ok(),
                    _ => return Err(Refused("navigation").into()),
                };
                if !started {
                    return Ok(false);
                }
                loop {
                    ensure!(Instant::now() < deadline, Refused("timeout"));
                    let progress = wait(&rx, deadline, &mut poll)?;
                    if matches!(progress, Progress::Document(false)) {
                        return Ok(false);
                    }
                    let Some(entry) = entry else {
                        return Ok(true);
                    };
                    let cursor = history::Cursor::read(view, deadline, &mut poll)?;
                    if cursor.is_some_and(|c| c.current == entry) {
                        return Ok(true);
                    }
                    if matches!(progress, Progress::Document(true)) {
                        return Ok(false);
                    }
                }
            })();
            let success = match result {
                Ok(success) => success,
                Err(e) if timed_out(&e) => {
                    cancelled.set(true);
                    view.Stop()?;
                    // Stop is asynchronous. Keep the listeners through cancellation so a
                    // late start cannot commit and its completion cannot satisfy the next action.
                    let drain = Instant::now() + Duration::from_millis(750);
                    while Instant::now() < drain {
                        match wait(&rx, drain, &mut poll) {
                            Ok(Progress::Document(_)) => break,
                            Ok(Progress::History) => continue,
                            Err(e) if timed_out(&e) => break,
                            Err(e) => return Err(e),
                        }
                    }
                    false
                }
                Err(e) => return Err(e),
            };
            self.history_move.requested.set(false);
            view.remove_NavigationStarting(starting)?;
            view.remove_NavigationCompleted(completed)?;
            view.remove_HistoryChanged(changed)?;
            self.navigation_state(view, !success || self.history_move.rejected.get())
        }
    }
}
