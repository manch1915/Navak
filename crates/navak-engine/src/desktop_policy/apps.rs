//! Application identity is listed without reading window text. Optional captions are read
//! only for live grants and are checked again at publication.
use super::*;
use navak_core::desktop::permissions::{AccessLevel, Category};
use navak_ipc::{DesktopApp, DesktopApps, DesktopAppsRequest};
use navak_mcp::{DesktopReadPermit, DesktopSlot};
use navak_redact::{LiveRedactor, Redactor};
use navak_win::desktop_window::{DesktopWindow, process_windows};
use std::time::Duration;
mod deadline;
use deadline::{Budget, Delivery, received};

const METHOD: &str = "desktop.apps";
const PAGE: usize = 16;
const WORK_TIMEOUT: Duration = Duration::from_secs(5);

fn refused() -> RpcError {
    roles::forbidden(METHOD)
}
fn missing() -> RpcError {
    RpcError::new(ErrorCode::Unavailable, "desktop inventory unavailable")
}

fn identity(path: &Path) -> Option<AppId> {
    let text = path.to_str()?;
    if text.len() >= 4096
        || text
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
    {
        return None;
    }
    path.file_name()?.to_str()?;
    Some(AppId::new(text, None))
}

fn masked(text: &str, mask: &Redactor, limit: usize) -> String {
    let text = mask.redact(text).text.replace(
        |c| {
            navak_core::desktop::line_control(c)
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        },
        " ",
    );
    let mut text = mask.redact(&text).text;
    if text.len() > limit {
        let end = text.floor_char_boundary(limit - 3);
        text.truncate(end);
        text.push('…');
    }
    text
}

struct BoundGrant {
    reference: String,
    processes: BoundProcesses,
}

struct Item {
    window: DesktopWindow,
    app: AppId,
    grant: Option<BoundGrant>,
    title: Option<String>,
}

struct PendingPage {
    items: Vec<Item>,
    more: bool,
}

struct Publication {
    page: PendingPage,
    mask_generation: u64,
    permit: Option<std::sync::Weak<DesktopReadPermit>>,
}

impl State {
    fn app_level(
        &self,
        session: &SessionId,
        app: &AppId,
        window: &DesktopWindow,
        reference: &str,
        expected: &BoundProcesses,
    ) -> Option<AccessLevel> {
        let target = self.targets.get(reference)?;
        let actual = target.processes.as_ref()?;
        if &target.session != session
            || &target.app != app
            || !target.lifetime.is_current()
            || !Arc::ptr_eq(&actual.application, &expected.application)
            || !Arc::ptr_eq(&actual.session_root, &expected.session_root)
            || !actual.live()
            || !window.matches(&actual.application)
        {
            return None;
        }
        let ceiling = self
            .policy
            .as_ref()?
            .categorizer
            .categorize(app)
            .ceiling()?;
        target
            .grants
            .reader()
            .level(app, Instant::now())
            .map(|level| level.min(ceiling))
    }

    fn inventory_grant(
        &self,
        session: &SessionId,
        app: &AppId,
        window: &DesktopWindow,
    ) -> Option<BoundGrant> {
        self.targets
            .iter()
            .filter_map(|(reference, t)| {
                let processes = t.processes.as_ref()?;
                let level = self.app_level(session, app, window, reference, processes)?;
                Some((level, reference, processes))
            })
            .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(a.1)))
            .map(|(_, reference, processes)| BoundGrant {
                reference: reference.clone(),
                processes: processes.clone(),
            })
    }
}

fn if_granted<G, T>(
    grant: Option<&G>,
    valid: impl FnOnce(&G) -> bool,
    read: impl FnOnce(&G) -> Result<Option<T>, RpcError>,
) -> Result<Option<T>, RpcError> {
    let Some(grant) = grant else {
        return Ok(None);
    };
    if !valid(grant) {
        return Err(refused());
    }
    read(grant)
}

async fn worker<T: Send + 'static>(
    slots: Arc<tokio::sync::Semaphore>,
    ctx: &ConnectionContext,
    lifetime: &PreviewSessionLease,
    budget: Budget,
    work: impl FnOnce(&dyn Fn() -> bool) -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    let phase = budget.phase(WORK_TIMEOUT);
    if !phase.open() {
        return Err(missing());
    }
    let slot = slots.try_acquire_owned().map_err(|_| missing())?;
    let result = snapshot::start_worker(slot, move |closed| {
        if closed() || !phase.open() {
            return Err(missing());
        }
        work(&|| closed() || !phase.open())
    })?;
    tokio::select! {
        biased;
        _=ctx.closed()=>Err(refused()),
        _=lifetime.revoked()=>Err(refused()),
        value=phase.wait(result)=>value?.map_err(|_|missing())?,
    }
}

impl DesktopPolicy {
    fn discover(&self, session: &SessionId, after: u32) -> Result<PendingPage, RpcError> {
        let categorizer = {
            let mut state = self.state.lock().map_err(|_| missing())?;
            state.refresh(&self.file);
            state
                .policy
                .as_ref()
                .ok_or_else(missing)?
                .categorizer
                .clone()
        };
        let mut windows = process_windows(after, PAGE + 1, |path| {
            identity(path).is_some_and(|app| categorizer.categorize(&app).ceiling().is_some())
        })
        .map_err(|_| missing())?;
        let more = windows.len() > PAGE;
        windows.truncate(PAGE);
        let mut state = self.state.lock().map_err(|_| missing())?;
        state.refresh(&self.file);
        let policy = state.policy.as_ref().ok_or_else(missing)?;
        let items = windows
            .into_iter()
            .filter_map(|window| {
                let app = identity(window.image())?;
                policy.categorizer.categorize(&app).ceiling()?;
                let grant = state.inventory_grant(session, &app, &window);
                Some(Item {
                    window,
                    app,
                    grant,
                    title: None,
                })
            })
            .collect();
        Ok(PendingPage { items, more })
    }

    fn read_app_titles(
        &self,
        page: &mut PendingPage,
        session: &SessionId,
        mask: &LiveRedactor,
        live: impl Fn() -> bool,
        mut read: impl FnMut(
            &DesktopWindow,
            &navak_win::pipe_peer::PeerProcess,
        ) -> Result<Option<String>, navak_win::Error>,
    ) -> Result<(), RpcError> {
        for row in &mut page.items {
            if !live() {
                return Err(refused());
            }
            row.title = if_granted(
                row.grant.as_ref(),
                |grant| {
                    let Ok(mut state) = self.state.lock() else {
                        return false;
                    };
                    state.refresh(&self.file);
                    state
                        .app_level(
                            session,
                            &row.app,
                            &row.window,
                            &grant.reference,
                            &grant.processes,
                        )
                        .is_some()
                },
                |grant| {
                    if !live() {
                        return Err(refused());
                    }
                    read(&row.window, &grant.processes.application)
                        .map(|v| v.map(|text| masked(&text, &mask.get(), 512)))
                        .map_err(|_| missing())
                },
            )?;
        }
        Ok(())
    }

    pub(crate) async fn apps(
        &self,
        manager: &navak_sessions::SessionManager,
        ctx: ConnectionContext,
        req: DesktopAppsRequest,
        mask: Option<Arc<LiveRedactor>>,
        slot: &DesktopSlot,
    ) -> Result<Reply, RpcError> {
        let (delivery, answer) = Delivery::channel(Budget::started(Instant::now()));
        let event = audit::Event::new(
            &req.session_id,
            if req.include_titles {
                audit::Action::ListAppsWithTitles
            } else {
                audit::Action::ListApps
            },
        );
        let session = req.session_id.clone();
        let state = self
            .list_apps(manager, ctx, req, mask, slot, delivery)
            .await;
        let result = received(state, answer);
        event.result(&result, audit::Outcome::Returned);
        result.map(|(page, tags)| {
            for t in tags {
                let mut read = audit::Event::new(&session, audit::Action::ReadTitle);
                read.bind(Some(t));
                read.emit(audit::Outcome::Returned);
            }
            Reply::DesktopApps(page)
        })
    }

    async fn list_apps(
        &self,
        manager: &navak_sessions::SessionManager,
        ctx: ConnectionContext,
        req: DesktopAppsRequest,
        mask: Option<Arc<LiveRedactor>>,
        slot: &DesktopSlot,
        mut delivery: Delivery,
    ) -> Result<(), RpcError> {
        let budget = delivery.budget;
        if ctx.protocol_minor() < navak_ipc::APPS_MINOR {
            return Err(RpcError::new(
                ErrorCode::UnsupportedVersion,
                "desktop.apps requires IPC 1.78",
            ));
        }
        budget
            .wait(self.interactive_peer(manager, &ctx, &req.session_id, METHOD))
            .await??;
        let session = ctx.role().own_session().ok_or_else(refused)?.clone();
        let lifetime = manager.preview_lease(&session).ok_or_else(refused)?;
        let mask = mask.ok_or_else(missing)?;
        let generation = mask.known().generation();
        let svc = self.clone();
        let id = session.clone();
        let mut page = worker(
            Arc::clone(&self.inventory_slots),
            &ctx,
            &lifetime,
            budget,
            move |closed| {
                if closed() {
                    return Err(refused());
                }
                svc.discover(&id, req.after_pid)
            },
        )
        .await?;
        let permit = if req.include_titles && page.items.iter().any(|r| r.grant.is_some()) {
            let permit = tokio::select! {biased;_=ctx.closed()=>return Err(refused()),_=lifetime.revoked()=>return Err(refused()),v=budget.admit(slot,&session)=>v?,};
            budget
                .wait(self.interactive_peer(manager, &ctx, &session, METHOD))
                .await??;
            let svc = self.clone();
            let id = session.clone();
            let masking = Arc::clone(&mask);
            let peer = ctx.clone();
            let generation = lifetime.clone();
            page = worker(
                Arc::clone(&self.snapshot_slots),
                &ctx,
                &lifetime,
                budget,
                move |closed| {
                    svc.read_app_titles(
                        &mut page,
                        &id,
                        &masking,
                        || !closed() && peer.session_peer_live() && generation.is_current(),
                        DesktopWindow::granted_title,
                    )?;
                    Ok(page)
                },
            )
            .await?;
            Some(Arc::new(permit))
        } else {
            None
        };
        budget
            .wait(self.interactive_peer(manager, &ctx, &session, METHOD))
            .await??;
        let svc = self.clone();
        let peer = ctx.clone();
        let lease = lifetime.clone();
        delivery.budget = budget.phase(WORK_TIMEOUT);
        // The request owns the active ticket. A worker blocked in Windows or on policy
        // may outlive the wait, but cannot keep the exclusive turn until it exits.
        let publication_permit = permit.as_ref().map(Arc::downgrade);
        let result = worker(
            Arc::clone(&self.inventory_slots),
            &ctx,
            &lifetime,
            delivery.budget,
            move |closed| {
                svc.publish_apps(
                    &session,
                    &lease,
                    &mask,
                    Publication {
                        page,
                        mask_generation: generation,
                        permit: publication_permit,
                    },
                    || !closed() && peer.session_peer_live(),
                    delivery,
                )
            },
        )
        .await;
        drop(permit);
        result
    }

    fn publish_apps(
        &self,
        session: &SessionId,
        lifetime: &PreviewSessionLease,
        mask: &LiveRedactor,
        publication: Publication,
        live: impl Fn() -> bool,
        delivery: Delivery,
    ) -> Result<(), RpcError> {
        let Publication {
            page,
            mask_generation,
            permit,
        } = publication;
        // Do not hold any policy lock when enumerating the desktop or redacting names.
        let redactor = mask.get();
        let mut prepared = Vec::new();
        for row in page.items {
            if !live() || !delivery.budget.open() {
                return Err(missing());
            }
            if !row.window.still_unique() {
                if row.title.is_some() {
                    return Err(refused());
                }
                continue;
            }
            let Some(label) = row.window.image().file_name().and_then(|v| v.to_str()) else {
                continue;
            };
            let label = masked(label, &redactor, 160);
            prepared.push((row, label));
        }
        let mut state = self.state.lock().map_err(|_| missing())?;
        state.refresh(&self.file);
        let policy = state.policy.as_ref().ok_or_else(missing)?;
        for (row, _) in &mut prepared {
            let valid = row.grant.as_ref().is_some_and(|g| {
                state
                    .app_level(session, &row.app, &row.window, &g.reference, &g.processes)
                    .is_some()
            });
            if !valid {
                if row.title.is_some() {
                    return Err(refused());
                }
                row.grant = None;
            }
        }
        // Keep every selected native handle and grant binding until publication. The session
        // guard is acquired only once; its own lifetime must not be locked again inside it.
        lifetime
            .if_current(|| {
                mask.known()
                    .at_generation(mask_generation, |_| {
                        if !live() {
                            return Err(refused());
                        }
                        let mut apps = Vec::new();
                        let mut tags = Vec::new();
                        let mut disclosed = Vec::new();
                        for (row, application) in &mut prepared {
                            let category = policy.categorizer.categorize(&row.app);
                            if category == Category::Forbidden || !row.window.current() {
                                if row.title.is_some() {
                                    return Err(refused());
                                }
                                continue;
                            }
                            let level = row.grant.as_ref().and_then(|g| {
                                let target = state.targets.get(&g.reference)?;
                                if !g.processes.live() {
                                    return None;
                                }
                                let ceiling = category.ceiling()?;
                                target
                                    .grants
                                    .reader()
                                    .level(&row.app, Instant::now())
                                    .map(|l| l.min(ceiling))
                            });
                            if row.title.is_some() {
                                let granted = row
                                    .grant
                                    .as_ref()
                                    .filter(|_| level.is_some())
                                    .ok_or_else(refused)?;
                                tags.push(audit::TargetTags::from_binding(
                                    session,
                                    &row.app,
                                    &granted.reference,
                                ));
                                disclosed.push((&row.window, &row.app, granted));
                            }
                            apps.push(DesktopApp {
                                process_id: row.window.pid(),
                                application: std::mem::take(application),
                                category,
                                granted: level,
                                title: row.title.take(),
                            });
                        }
                        let next_after_pid = if page.more {
                            Some(apps.last().ok_or_else(missing)?.process_id)
                        } else {
                            None
                        };
                        let still_granted = disclosed.iter().all(|(window, app, grant)| {
                            grant.processes.live()
                                && window.matches(&grant.processes.application)
                                && state.targets.get(&grant.reference).is_some_and(|t| {
                                    t.grants.reader().level(app, Instant::now()).is_some()
                                })
                        });
                        if !still_granted || !live() {
                            return Err(refused());
                        }
                        let active = permit.as_ref().and_then(std::sync::Weak::upgrade);
                        delivery.send(
                            (
                                DesktopApps {
                                    apps,
                                    next_after_pid,
                                },
                                tags,
                            ),
                            active.as_deref(),
                        )
                    })
                    .ok_or_else(missing)?
            })
            .ok_or_else(refused)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_absent_or_revoked_grant_issues_no_caption_query() {
        let calls = std::cell::Cell::new(0);
        let read = |_: &u8| {
            calls.set(calls.get() + 1);
            Ok(Some(1))
        };
        assert_eq!(if_granted(None, |_| true, read).unwrap(), None);
        assert!(if_granted(Some(&1), |_| false, read).is_err());
        assert_eq!(calls.get(), 0);
        assert_eq!(if_granted(Some(&1), |_| true, read).unwrap(), Some(1));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn application_fields_are_masked_before_unicode_cutoffs_and_fit_one_stdio_reply() {
        use navak_redact::{KnownSecrets, Lang, Rules};
        let private = "innocuous-catalogue-marker";
        let mask = Redactor::new(
            Rules::builtin().unwrap(),
            KnownSecrets::from_values([private]),
            Lang::En,
        );
        for bound in [160, 512] {
            let raw = format!("{}{}Ж", "я".repeat((bound - 4) / 2), private);
            let text = masked(&raw, &mask, bound);
            assert!(
                text.len() <= bound && !text.contains("inno") && text.is_char_boundary(text.len())
            );
        }
        let difficult = "\\\"".repeat(400);
        let items = (1..=PAGE)
            .map(|n| DesktopApp {
                process_id: n as u32,
                application: masked(&difficult, &mask, 160),
                category: Category::Other,
                granted: Some(AccessLevel::View),
                title: Some(masked(&difficult, &mask, 512)),
            })
            .collect();
        let page = DesktopApps {
            apps: items,
            next_after_pid: Some(PAGE as u32),
        };
        let wrapped = navak_core::desktop::wrap_untrusted(
            "local applications",
            &serde_json::to_string(&page).unwrap(),
        );
        let line=serde_json::to_vec(&serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":wrapped}]}})).unwrap();
        assert!(line.len() < 65535);
    }

    #[tokio::test]
    #[ignore = "needs the owned snapshot fixture on a private desktop"]
    async fn granted_captions_do_not_cross_processes_revocation_mask_changes_or_window_loss() {
        use navak_core::desktop::permissions::DEFAULT_IDLE_LIMIT;
        use navak_redact::{KnownSecrets, Lang, Rules, SharedKnown};
        use navak_win::pipe_peer::PeerProcess;
        use std::cell::Cell;
        use std::io::BufRead as _;
        use std::process::{Child, Stdio};
        struct Fixture(Child);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let executable = PathBuf::from(std::env::var_os("NAVAK_SNAPSHOT_APP_FIXTURE").unwrap());
        let launch = || {
            let mut child = Fixture(
                navak_win::spawn::command(&executable)
                    .arg("--snapshot-fixture")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            let mut ready = String::new();
            std::io::BufReader::new(child.0.stdout.take().unwrap())
                .read_line(&mut ready)
                .unwrap();
            // The synthetic window refuses to start anywhere except a private harness desktop.
            assert_eq!(ready.trim(), "SNAPSHOT_READY");
            child
        };
        let mut first = launch();
        let second = launch();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.toml");
        Config::default().save(&file).unwrap();
        let service = DesktopPolicy::new(file);
        let (manager, id) = super::super::tests::session(folder.path()).await;
        let lease = manager.preview_lease(&id).unwrap();
        let granted = Arc::new(PeerProcess::open(first.0.id()).unwrap());
        let own = Arc::new(PeerProcess::open(std::process::id()).unwrap());
        let app = identity(&granted.image_path().unwrap()).unwrap();
        let gateway = navak_mcp::Gateway::start(
            navak_core::mcp::McpConfig::default(),
            navak_mcp::GatewayOptions::new("app-list-private-test", folder.path().join("catalog")),
        )
        .await
        .unwrap();
        let slot = gateway.install_desktop().unwrap();
        let known = SharedKnown::from_known(KnownSecrets::from_values(["m9-private-known-window"]));
        let mask = LiveRedactor::new(Rules::builtin().unwrap(), known.clone(), Lang::En);
        let calls = Cell::new(0usize);
        let collect = || {
            let mut page = service.discover(&id, 0).unwrap();
            service
                .read_app_titles(
                    &mut page,
                    &id,
                    &mask,
                    || true,
                    |window, handle| {
                        assert_eq!(window.pid(), first.0.id());
                        calls.set(calls.get() + 1);
                        window.granted_title(handle)
                    },
                )
                .unwrap();
            page
        };
        let no_grant = collect();
        assert!(
            no_grant
                .items
                .iter()
                .any(|i| i.window.pid() == first.0.id())
        );
        let other = no_grant
            .items
            .iter()
            .find(|i| i.window.pid() == second.0.id())
            .unwrap();
        assert!(other.window.granted_title(&granted).is_err());
        assert_eq!(calls.get(), 0);
        let start = Instant::now() - Duration::from_secs(1);
        let give = || {
            let mut state = service.state.lock().unwrap();
            super::super::tests::consent(&mut state, &manager, &id, "owned-app-ref", &app, start);
            state.targets.get_mut("owned-app-ref").unwrap().processes = Some(BoundProcesses {
                application: Arc::clone(&granted),
                session_root: Arc::clone(&own),
            });
        };
        give();
        let native_turn = Arc::new(slot.admit(&id).await.unwrap());
        let publish = |page| {
            let (delivery, answer) = Delivery::channel(Budget::started(Instant::now()));
            received(
                service.publish_apps(&id, &lease, &mask, page, || true, delivery),
                answer,
            )
        };
        let output = publish(Publication {
            page: collect(),
            mask_generation: known.generation(),
            permit: Some(Arc::downgrade(&native_turn)),
        })
        .unwrap()
        .0;
        assert_eq!(calls.get(), 1);
        let title = output
            .apps
            .iter()
            .find(|r| r.process_id == first.0.id())
            .unwrap()
            .title
            .as_deref()
            .unwrap();
        assert!(
            title.contains("Snapshot fixture public") && !title.contains("m9-private-known-window")
        );
        assert!(
            output
                .apps
                .iter()
                .find(|r| r.process_id == second.0.id())
                .unwrap()
                .title
                .is_none()
        );
        assert!(
            service.state.lock().unwrap().targets["owned-app-ref"]
                .grants
                .reader()
                .level(&app, start + DEFAULT_IDLE_LIMIT + Duration::from_millis(1))
                .is_none()
        );
        let read = Publication {
            page: collect(),
            mask_generation: known.generation(),
            permit: Some(Arc::downgrade(&native_turn)),
        };
        service
            .state
            .lock()
            .unwrap()
            .revoke(&navak_ipc::DesktopRevoke {
                session_id: id.clone(),
                target: "owned-app-ref".into(),
            });
        assert!(publish(read).is_err());
        give();
        let read = Publication {
            page: collect(),
            mask_generation: known.generation(),
            permit: Some(Arc::downgrade(&native_turn)),
        };
        let temporary = known.scope("synthetic-transient-caption").unwrap();
        drop(temporary);
        assert!(publish(read).is_err());
        let read = Publication {
            page: collect(),
            mask_generation: known.generation(),
            permit: Some(Arc::downgrade(&native_turn)),
        };
        first.0.kill().unwrap();
        first.0.wait().unwrap();
        assert!(publish(read).is_err());
        drop(native_turn);
        gateway.shutdown(Duration::from_secs(1)).await;
    }
}
