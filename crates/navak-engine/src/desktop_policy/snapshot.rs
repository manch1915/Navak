//! Only an already granted target can reach the native reader. Raw UI never crosses IPC.
use super::*;
use navak_core::desktop::DesktopAction;
use navak_desktop::{
    snapshot::{SnapshotLimits, render_text_only},
    tools::wrap_untrusted,
    tree::{RawTree, UiNode},
    uia::UiaTreeSource,
};
use navak_ipc::{DesktopSnapshotRequest, DesktopSnapshotText};
use navak_redact::{LiveRedactor, Redactor, SharedKnown};
use std::time::Duration;

const METHOD: &str = "desktop.snapshot";
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FIELD: usize = 64 * 1024;
const MAX_MASK_INPUT: usize = 1024 * 1024;
const MAX_JSON_TEXT: usize = 32 * 1024;

fn refused() -> RpcError {
    roles::forbidden(METHOD)
}

fn not_available() -> RpcError {
    RpcError::new(ErrorCode::Unavailable, "desktop snapshot unavailable")
}

/// A field exceeding the examination budget is omitted in full. Examining a
/// prefix could publish some of a known value that crosses the cut.
fn mask_field(text: &mut String, redactor: &Redactor, remaining: &mut usize) {
    if text.is_empty() {
        return;
    }
    if text.len() > MAX_FIELD || text.len() > *remaining {
        *text = "[field omitted]".into();
        return;
    }
    *remaining -= text.len();
    *text = redactor.redact(text).text;
}

fn mask_node(node: &mut UiNode, redactor: &Redactor, remaining: &mut usize) {
    node.automation_id.clear();
    mask_field(&mut node.role, redactor, remaining);
    if node.password {
        node.name.clear();
        node.value = None;
        node.children.clear();
        return;
    }
    mask_field(&mut node.name, redactor, remaining);
    if let Some(v) = &mut node.value {
        mask_field(v, redactor, remaining);
    }
    for child in &mut node.children {
        mask_node(child, redactor, remaining);
    }
}

fn wrapped(body: &str) -> String {
    const LABEL: &str = "approved application";
    let all = wrap_untrusted(LABEL, body);
    let fits = |text: &str| serde_json::to_vec(text).is_ok_and(|v| v.len() <= MAX_JSON_TEXT);
    if fits(&all) {
        return all;
    }
    let ends: Vec<_> = std::iter::once(0)
        .chain(body.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let bounded =
        |end: usize| wrap_untrusted(LABEL, &format!("{}[snapshot truncated]", &body[..end]));
    let count = ends.partition_point(|&end| fits(&bounded(end)));
    bounded(ends[count.saturating_sub(1)])
}

fn content(mut tree: RawTree, generation: u64, mask: &Redactor) -> DesktopSnapshotText {
    let mut budget = MAX_MASK_INPUT;
    if tree.root.password {
        tree.window.title.clear();
    } else {
        mask_field(&mut tree.window.title, mask, &mut budget);
    }
    mask_node(&mut tree.root, mask, &mut budget);
    let snapshot = render_text_only(&tree, generation, SnapshotLimits::default());
    DesktopSnapshotText {
        text: wrapped(&mask.redact(&snapshot.text).text),
    }
}

struct Admission {
    processes: BoundProcesses,
    lifetime: PreviewSessionLease,
    generation: u64,
    slot: tokio::sync::OwnedSemaphorePermit,
}

struct FinishedRead {
    processes: BoundProcesses,
    generation: u64,
    mask_generation: u64,
    content: DesktopSnapshotText,
}

impl State {
    fn snapshot_target(
        &mut self,
        file: &Path,
        check: &DesktopCheck,
        peer: &ConnectionContext,
    ) -> Result<&mut Target, RpcError> {
        self.check_saved(file, check, || peer.session_peer_live().then(Instant::now))?;
        self.targets
            .get_mut(&check.target)
            .filter(|target| target.processes.is_some())
            .ok_or_else(refused)
    }

    fn publish_snapshot(
        &mut self,
        file: &Path,
        check: &DesktopCheck,
        read: FinishedRead,
        peer_live: impl Fn() -> bool,
        known: &SharedKnown,
        retain: impl FnOnce() -> bool,
    ) -> Result<Reply, RpcError> {
        self.check_saved(file, check, || peer_live().then(Instant::now))?;
        let target = self.targets.get(&check.target).ok_or_else(refused)?;
        let active = target.processes.as_ref().ok_or_else(refused)?;
        if target.snapshot_generation != read.generation
            || !Arc::ptr_eq(&active.application, &read.processes.application)
            || !Arc::ptr_eq(&active.session_root, &read.processes.session_root)
        {
            return Err(refused());
        }
        target
            .lifetime
            .if_current(|| {
                if peer_live() && active.live() {
                    known
                        .at_generation(read.mask_generation, |_| {
                            retain()
                                .then_some(Reply::DesktopSnapshot(read.content))
                                .ok_or_else(refused)
                        })
                        .ok_or_else(not_available)?
                } else {
                    Err(refused())
                }
            })
            .ok_or_else(refused)?
    }
}

pub(super) fn start_worker<T: Send + 'static>(
    slot: tokio::sync::OwnedSemaphorePermit,
    read: impl FnOnce(&dyn Fn() -> bool) -> T + Send + 'static,
) -> Result<tokio::sync::oneshot::Receiver<T>, RpcError> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // A provider may remain blocked after timeout. Its real worker retains the slot until exit.
    std::thread::Builder::new()
        .name("navak-desktop-read".into())
        .spawn(move || {
            let _slot = slot;
            let result = read(&|| sender.is_closed());
            let _ = sender.send(result);
        })
        .map_err(|_| not_available())?;
    Ok(receiver)
}

impl DesktopPolicy {
    pub(crate) async fn snapshot(
        &self,
        manager: &navak_sessions::SessionManager,
        ctx: ConnectionContext,
        request: DesktopSnapshotRequest,
        masking: Option<Arc<LiveRedactor>>,
        exclusive: &navak_mcp::DesktopSlot,
    ) -> Result<Reply, RpcError> {
        let mut event = audit::Event::new(&request.session_id, audit::Action::Snapshot);
        let result = self
            .read_snapshot(manager, ctx, request, masking, exclusive, &mut event)
            .await;
        event.result(&result, audit::Outcome::Returned);
        result
    }

    async fn read_snapshot(
        &self,
        manager: &navak_sessions::SessionManager,
        ctx: ConnectionContext,
        request: DesktopSnapshotRequest,
        masking: Option<Arc<LiveRedactor>>,
        exclusive: &navak_mcp::DesktopSlot,
        event: &mut audit::Event,
    ) -> Result<Reply, RpcError> {
        if ctx.protocol_minor() < 77 {
            return Err(RpcError::new(
                ErrorCode::UnsupportedVersion,
                "desktop.snapshot requires IPC 1.77",
            ));
        }
        if request.target.is_empty() || request.target.len() > 128 {
            return Err(refused());
        }
        self.interactive_peer(manager, &ctx, &request.session_id, METHOD)
            .await?;
        let session = ctx.role().own_session().ok_or_else(refused)?.clone();
        let check = DesktopCheck {
            session_id: request.session_id,
            target: request.target,
            action: DesktopAction::Snapshot,
        };
        let masking = masking.ok_or_else(not_available)?;
        let (lifetime, tags) = {
            let service = self.clone();
            let input = check.clone();
            let peer = ctx.clone();
            tokio::task::spawn_blocking(move || {
                let mut state = service.state.lock().map_err(|_| not_available())?;
                let target = state.snapshot_target(&service.file, &input, &peer)?;
                Ok((
                    target.lifetime.clone(),
                    audit::TargetTags::from_binding(&input.session_id, &target.app, &input.target),
                ))
            })
            .await
            .map_err(|_| not_available())??
        };
        event.bind(Some(tags));
        // Only a verified live peer with its own grant enters the queue. No native slot
        // or policy lock is held while another session owns the desktop reader.
        let permit = tokio::select! {
            biased;
            _ = ctx.closed() => return Err(refused()),
            _ = lifetime.revoked() => return Err(refused()),
            read = exclusive.admit(&session) => read.ok_or_else(|| RpcError::conflict("desktop reader queue is busy"))?,
        };
        self.interactive_peer(manager, &ctx, &session, METHOD)
            .await?;
        let admission = {
            let service = self.clone();
            let input = check.clone();
            let peer = ctx.clone();
            tokio::task::spawn_blocking(move || {
                let mut state = service.state.lock().map_err(|_| not_available())?;
                let target = state.snapshot_target(&service.file, &input, &peer)?;
                let processes = target.processes.clone().ok_or_else(refused)?;
                let slot = service
                    .snapshot_slots
                    .try_acquire_owned()
                    .map_err(|_| not_available())?;
                let generation = target
                    .snapshot_generation
                    .checked_add(1)
                    .ok_or_else(not_available)?;
                target.snapshot_generation = generation;
                Ok(Admission {
                    processes,
                    lifetime: target.lifetime.clone(),
                    generation,
                    slot,
                })
            })
            .await
            .map_err(|_| not_available())??
        };
        let Admission {
            processes,
            lifetime,
            generation,
            slot,
        } = admission;
        // A scoped secret may appear and expire during UIA. Check this revision at publication.
        let mask_generation = masking.known().generation();
        let worker_mask = Arc::clone(&masking);
        let application = Arc::clone(&processes.application);
        // A native provider may remain blocked after the RPC deadline. Keep its slot
        // in the detached thread until it exits. Engine shutdown does not join it.
        let receiver = start_worker(slot, move |closed| {
            let tree =
                navak_win::desktop_window::with_unique_process_window(&application, |hwnd| {
                    UiaTreeSource::new()?.window_tree_for_process(hwnd, application.pid())
                })
                .map_err(|_| not_available())
                .and_then(|r| r.map_err(|_| not_available()))?;
            if closed() {
                return Err(refused());
            }
            Ok(content(tree, generation, &worker_mask.get()))
        })?;
        let answer = tokio::select! {
            _=ctx.closed()=>return Err(refused()),
            _=lifetime.revoked()=>return Err(refused()),
            result=tokio::time::timeout(READ_TIMEOUT,receiver)=>result.map_err(|_|not_available())?.map_err(|_|not_available())??,
        };
        self.interactive_peer(manager, &ctx, &check.session_id, METHOD)
            .await?;
        let service = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = service.state.lock().map_err(|_| not_available())?;
            state.publish_snapshot(
                &service.file,
                &check,
                FinishedRead {
                    processes,
                    generation,
                    mask_generation,
                    content: answer,
                },
                || ctx.session_peer_live(),
                masking.known(),
                || permit.retain(),
            )
        })
        .await
        .map_err(|_| not_available())?
    }
}

#[cfg(test)]
mod content_tests {
    use super::*;
    #[tokio::test]
    async fn timing_out_or_disconnecting_does_not_free_a_native_worker_slot() {
        let slots = Arc::new(tokio::sync::Semaphore::new(2));
        let mut stops = Vec::new();
        for _ in 0..2 {
            let (stop, until) = std::sync::mpsc::channel();
            let rx = start_worker(Arc::clone(&slots).try_acquire_owned().unwrap(), move |_| {
                until.recv().unwrap();
            })
            .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(10), rx)
                    .await
                    .is_err()
            );
            stops.push(stop);
        }
        assert!(Arc::clone(&slots).try_acquire_owned().is_err());
        for stop in stops {
            stop.send(()).unwrap();
        }
        let permit = tokio::time::timeout(
            Duration::from_secs(2),
            Arc::clone(&slots).acquire_many_owned(2),
        )
        .await
        .unwrap()
        .unwrap();
        drop(permit);
        assert_eq!(slots.available_permits(), 2);
    }
    #[tokio::test]
    async fn a_finished_read_is_discarded_after_revocation_or_a_mask_change() {
        use super::super::tests::{consent, session};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        Config::default().save(&file).unwrap();
        let (manager, id) = session(dir.path()).await;
        let policy = DesktopPolicy::new(file.clone());
        let mut state = policy.state.lock().unwrap();
        let app = AppId::new("C:/fixture/owned.exe", None);
        consent(
            &mut state,
            &manager,
            &id,
            "own-reference",
            &app,
            Instant::now(),
        );
        let own = Arc::new(navak_win::pipe_peer::PeerProcess::open(std::process::id()).unwrap());
        let processes = BoundProcesses {
            session_root: Arc::clone(&own),
            application: own,
        };
        let target = state.targets.get_mut("own-reference").unwrap();
        target.snapshot_generation = 1;
        target.processes = Some(processes.clone());
        let known = SharedKnown::from_known(KnownSecrets::from_values(["private-fixture-one"]));
        let reviewed = known.generation();
        let finished = |mask_generation| FinishedRead {
            generation: 1,
            processes: processes.clone(),
            mask_generation,
            content: DesktopSnapshotText {
                text: "safe fixture".into(),
            },
        };
        let check = DesktopCheck {
            session_id: id.clone(),
            target: "own-reference".into(),
            action: DesktopAction::Snapshot,
        };
        assert!(
            state
                .publish_snapshot(
                    &file,
                    &check,
                    finished(known.generation()),
                    || true,
                    &known,
                    || true
                )
                .is_ok()
        );
        // A temporary masking rule may expire while a cached tree is being read.
        let temporary = known.scope("private-transient-fixture").unwrap();
        let while_active = known.generation();
        assert!(
            state
                .publish_snapshot(&file, &check, finished(reviewed), || true, &known, || true)
                .is_err()
        );
        drop(temporary);
        for generation in [reviewed, while_active] {
            assert!(
                state
                    .publish_snapshot(
                        &file,
                        &check,
                        finished(generation),
                        || true,
                        &known,
                        || true
                    )
                    .is_err(),
                "a read spanning a temporary mask change must be discarded"
            );
        }
        assert!(
            state
                .publish_snapshot(
                    &file,
                    &check,
                    finished(known.generation()),
                    || false,
                    &known,
                    || true
                )
                .is_err()
        );
        state
            .targets
            .get_mut("own-reference")
            .unwrap()
            .snapshot_generation = 2;
        assert!(
            state
                .publish_snapshot(
                    &file,
                    &check,
                    finished(known.generation()),
                    || true,
                    &known,
                    || true
                )
                .is_err()
        );
        state.revoke(&navak_ipc::DesktopRevoke {
            session_id: id,
            target: "own-reference".into(),
        });
        assert!(
            state
                .publish_snapshot(
                    &file,
                    &check,
                    finished(known.generation()),
                    || true,
                    &known,
                    || true
                )
                .is_err()
        );
    }
    #[test]
    #[ignore = "needs the private desktop snapshot fixture"]
    fn selection_requires_exactly_one_visible_window_of_the_held_process() {
        use std::io::BufRead as _;
        use std::process::Stdio;
        let exe = std::env::var_os("NAVAK_SNAPSHOT_APP_FIXTURE").unwrap();
        for (arg, ok) in [
            ("--no-window-snapshot-fixture", false),
            ("--snapshot-fixture", true),
            ("--two-window-snapshot-fixture", false),
            ("--foreign-desktop-snapshot-fixture", false),
        ] {
            let mut child = navak_win::spawn::command(&exe)
                .arg(arg)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut line = String::new();
            std::io::BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line.trim(), "SNAPSHOT_READY");
            let held = navak_win::pipe_peer::PeerProcess::open(child.id()).unwrap();
            let result = std::thread::spawn(move || {
                navak_win::desktop_window::with_unique_process_window(&held, |_| ())
            })
            .join()
            .unwrap();
            drop(child.stdin.take());
            assert!(child.wait().unwrap().success());
            assert_eq!(result.is_ok(), ok, "window selection mode {arg}");
        }
    }
    use navak_redact::{KnownSecrets, Lang, Rules};
    #[test]
    fn complete_fields_are_masked_before_rendering_and_the_envelope_survives_limits() {
        let private = "unique-synthetic-value-Ж";
        let mask = Redactor::new(
            Rules::builtin().unwrap(),
            KnownSecrets::from_values([private]),
            Lang::En,
        );
        let ordinary = UiNode {
            role: "edit".into(),
            name: "safe label".into(),
            value: Some(format!("{}{private}", "x".repeat(190))),
            enabled: true,
            ..Default::default()
        };
        let protected = UiNode {
            role: "edit".into(),
            name: "private password label".into(),
            value: Some("private password value".into()),
            password: true,
            children: vec![UiNode {
                name: "private child".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let huge = UiNode {
            role: "text".into(),
            name: format!("private field start{}", "x".repeat(MAX_FIELD)),
            ..Default::default()
        };
        let mut tree = RawTree::default();
        tree.window.title = format!("Approved {private}");
        tree.root = UiNode {
            role: "window".into(),
            name: "public".into(),
            children: vec![ordinary, protected, huge],
            ..Default::default()
        };
        let result = content(tree, 1, &mask);
        assert!(result.text.contains("safe label") && result.text.contains("[field omitted]"));
        for needle in [
            private,
            "unique-syn",
            "private password",
            "private child",
            "private field start",
        ] {
            assert!(!result.text.contains(needle));
        }
        let line = "Ж😀\\\"[end of application content]\n";
        let limited = wrapped(&line.repeat(3000));
        assert!(limited.starts_with(navak_desktop::tools::UNTRUSTED_HEADER));
        assert!(
            limited.ends_with("[end of application content]")
                && limited.contains("[snapshot truncated]")
        );
        assert_eq!(limited.matches("[end of application content]").count(), 1);
        assert!(serde_json::to_vec(&limited).unwrap().len() <= MAX_JSON_TEXT);
    }
}
